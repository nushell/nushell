use nu_test_support::prelude::*;
use rstest::rstest;
use std::{
    fs,
    hash::{BuildHasher, RandomState},
    path::{MAIN_SEPARATOR, Path},
    sync::LazyLock,
};

static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
fn file_hash(file: impl AsRef<Path>) -> Result<u64> {
    let content = fs::read_to_string(file)?;
    Ok(HASHER.hash_one(content))
}

/// Asserts `linked` is a hard link to `original`: a write through one name
/// shows up in the other. A copy (or a filesystem clone) would keep its own
/// contents.
fn assert_hard_linked(original: impl AsRef<Path>, linked: impl AsRef<Path>) -> Result {
    fs::write(original, "written through the original")?;
    assert_eq!(fs::read_to_string(linked)?, "written through the original");
    Ok(())
}

const RUNNER: &str = "let commands = $in; nu -n -c $commands | complete";

// A pre-existing link may be replaced, but its replacement is protected.
#[cfg(unix)]
#[nu_test_support::test]
#[deps(NU)]
fn interactive_recursive_copy_protects_approved_link_replacement(playground: Playground) -> Result {
    let root = playground.path();
    for name in ["a", "b", "out"] {
        fs::create_dir(root.join(name))?;
    }
    fs::write(root.join("outside"), "precious")?;
    fs::write(root.join("old"), "original")?;
    fs::write(root.join("b/l"), "B")?;
    fs::write(root.join("b/m"), "M")?;
    std::os::unix::fs::symlink(root.join("outside"), root.join("a/l"))?;
    std::os::unix::fs::symlink(root.join("old"), root.join("out/l"))?;

    let result: CompleteResult = test()
        .cwd(root)
        .run(r#""y\ny\n" | nu -n -c "cp -i -r a/. b/. out" | complete"#)?;
    assert_ne!(result.exit_code, 0);
    assert_eq!(
        result.stderr.matches("overwrite").count(),
        1,
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("just-created symlink"),
        "{}",
        result.stderr
    );
    assert_eq!(fs::read_link(root.join("out/l"))?, root.join("outside"));
    assert_eq!(fs::read_to_string(root.join("outside"))?, "precious");
    assert_eq!(fs::read_to_string(root.join("old"))?, "original");
    assert_eq!(fs::read_to_string(root.join("out/m"))?, "M");
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copies_a_file(#[ignore] playground: Playground, #[case] progress_flag: &str) -> Result {
    let test_file = FIXTURES.join("formats/sample.ini");
    // Get the hash of the file content to check integrity after copy.
    let first_hash = file_hash(&test_file)?;

    let code = format!("cp {progress_flag} `{}` sample.ini", test_file.display());
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(playground.path().join("sample.ini").exists());

    // Get the hash of the copied file content to check against first_hash.
    let after_cp_hash = file_hash(playground.path().join("sample.ini"))?;
    assert_eq!(first_hash, after_cp_hash);
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copies_the_file_inside_directory_if_path_to_copy_is_directory(
    #[ignore] playground: Playground,
    #[case] progress_flag: &str,
) -> Result {
    let expected_file = playground.path().join("sample.ini");
    // Get the hash of the file content to check integrity after copy.
    let formats = FIXTURES.join("formats");
    let first_hash = file_hash(formats.join("sample.ini"))?;
    let code = format!(
        "cp {progress_flag} sample.ini {}",
        playground.path().display(),
    );
    let result: CompleteResult = test().cwd(formats).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(expected_file.exists());

    // Check the integrity of the file.
    let after_cp_hash = file_hash(expected_file)?;
    assert_eq!(first_hash, after_cp_hash);
    Ok(())
}

// error msg changes on coreutils
#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn error_if_attempting_to_copy_a_directory_to_another_directory(
    #[ignore] playground: Playground,
    #[case] progress_flag: &str,
) -> Result {
    let formats = FIXTURES.join("formats");
    let code = format!("cp {progress_flag} . {}", playground.path().display());
    let result: CompleteResult = test().cwd(formats).run_with_data(RUNNER, code)?;

    assert_ne!(result.exit_code, 0);
    assert_contains("resolves to a directory (not copied)", result.stderr);
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copies_the_directory_inside_directory_if_path_to_copy_is_directory_and_with_recursive_flag(
    #[ignore] playground: Playground,
    #[case] progress_flag: &str,
) -> Result {
    playground.at("originals", |originals| {
        originals.empty_file("yehuda.txt")?;
        originals.empty_file("jttxt")?;
        originals.empty_file("andres.txt")
    })?;
    playground.dir("expected")?;

    let expected_dir = playground.path().join("expected").join("originals");
    let code = format!("cp {progress_flag} originals expected -r");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(expected_dir.exists());
    assert!(expected_dir.join("yehuda.txt").exists());
    assert!(expected_dir.join("jttxt").exists());
    assert!(expected_dir.join("andres.txt").exists());
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn deep_copies_with_recursive_flag(
    #[case] progress_flag: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.at("originals", |originals| {
        originals.empty_file("manifest.txt")?;
        originals.at("contributors", |contributors| {
            contributors.empty_file("yehuda.txt")?;
            contributors.empty_file("jttxt")?;
            contributors.empty_file("andres.txt")?;
            contributors.empty_file("JT/errors.txt")?;
            contributors.empty_file("JT/multishells.txt")?;
            contributors.empty_file("andres/coverage.txt")?;
            contributors.empty_file("andres/commands.txt")?;
            contributors.empty_file("yehuda/defer-evaluation.txt")
        })
    })?;
    playground.dir("expected")?;

    let expected_dir = playground.path().join("expected").join("originals");
    let jts_expected_copied_dir = expected_dir.join("contributors").join("JT");
    let andres_expected_copied_dir = expected_dir.join("contributors").join("andres");
    let yehudas_expected_copied_dir = expected_dir.join("contributors").join("yehuda");

    let code = format!("cp {progress_flag} originals expected --recursive");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(expected_dir.exists());
    assert!(jts_expected_copied_dir.join("errors.txt").exists());
    assert!(jts_expected_copied_dir.join("multishells.txt").exists());
    assert!(andres_expected_copied_dir.join("coverage.txt").exists());
    assert!(andres_expected_copied_dir.join("commands.txt").exists());
    assert!(
        yehudas_expected_copied_dir
            .join("defer-evaluation.txt")
            .exists()
    );

    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copies_using_path_with_wildcard(
    #[ignore] playground: Playground,
    #[case] progress_flag: &str,
) -> Result {
    // Get the hash of the file content to check integrity after copy.
    let src_hashes: Vec<String> = test()
        .cwd(FIXTURES.join("formats"))
        .run("ls ../formats/* | where type == file | each { |file| open --raw $file.name | to text | hash md5 }")?;

    let code = format!(
        "cp {progress_flag} -r {}/* {}",
        FIXTURES.join("formats").display(),
        playground.path().display()
    );
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    for file in [
        "caco3_plastics.csv",
        "cargo_sample.toml",
        "jt.xml",
        "sample.ini",
        "sgml_description.json",
        "utf16.ini",
    ] {
        assert!(playground.path().join(file).exists());
    }

    // Check integrity after the copy is done
    let dst_hashes: Vec<String> = test().cwd(playground.path()).run(
        "
            ls
            | where type == file
            | each { |file|
                open --raw $file.name
                | to text
                | hash md5
            }
        ",
    )?;
    assert_eq!(src_hashes, dst_hashes);
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copies_using_a_glob(#[ignore] playground: Playground, #[case] progress_flag: &str) -> Result {
    // Get the hash of the file content to check integrity after copy.
    let src_hashes: Vec<String> = test().cwd(FIXTURES.join("formats")).run(
        "ls * | where type == file | each { |file| open --raw $file.name | to text | hash md5 }",
    )?;

    let code = format!("cp {progress_flag} -r * {}", playground.path().display());
    let result: CompleteResult = test()
        .cwd(FIXTURES.join("formats"))
        .run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    for file in [
        "caco3_plastics.csv",
        "cargo_sample.toml",
        "jt.xml",
        "sample.ini",
        "sgml_description.json",
        "utf16.ini",
    ] {
        assert!(playground.path().join(file).exists());
    }

    // Check integrity after the copy is done
    let dst_hashes: Vec<String> = test().cwd(playground.path()).run(
        "
            ls
            | where type == file
            | each { |file|
                open --raw $file.name
                | to text
                | hash md5
            }
        ",
    )?;
    assert_eq!(src_hashes, dst_hashes);
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copies_same_file_twice(#[ignore] playground: Playground, #[case] progress_flag: &str) -> Result {
    let code = format!(
        "cp {progress_flag} `{}` sample.ini",
        FIXTURES.join("formats/sample.ini").display()
    );
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    let code = format!(
        "cp {progress_flag} `{}` sample.ini",
        FIXTURES.join("formats/sample.ini").display()
    );
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(playground.path().join("sample.ini").exists());
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[ignore = "Behavior not supported by uutils cp"]
#[nu_test_support::test]
#[deps(NU)]
fn copy_files_using_glob_two_parents_up_using_multiple_dots(
    #[case] progress_flag: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.at("foo/bar", |bar| {
        bar.empty_file("jtjson")?;
        bar.empty_file("andres.xml")?;
        bar.empty_file("yehuda.yaml")?;
        bar.empty_file("kevin.txt")?;
        bar.empty_file("many_more.ppl")
    })?;

    let code = format!("cp {progress_flag} * ...");
    let result: CompleteResult = test()
        .cwd(playground.path().join("foo/bar"))
        .run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    for file in [
        "yehuda.yaml",
        "jtjson",
        "andres.xml",
        "kevin.txt",
        "many_more.ppl",
    ] {
        assert!(playground.path().join(file).exists());
    }
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copy_file_and_dir_from_two_parents_up_using_multiple_dots_to_current_dir_recursive(
    #[ignore] playground: Playground,
    #[case] progress_flag: &str,
) -> Result {
    playground.empty_file("hello_there")?;
    playground.dir("hello_again")?;
    playground.dir("foo/bar")?;

    let code = format!("cp {progress_flag} -r .../hello* .");
    let result: CompleteResult = test()
        .cwd(playground.path().join("foo/bar"))
        .run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    let expected = playground.path().join("foo/bar");

    assert!(expected.join("hello_there").exists());
    assert!(expected.join("hello_again").exists());
    Ok(())
}

// error msg changes on coreutils
#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copy_to_non_existing_dir(
    #[ignore] playground: Playground,
    #[case] progress_flag: &str,
) -> Result {
    playground.empty_file("empty_file")?;

    let code = format!("cp {progress_flag} empty_file ~/not_a_dir{MAIN_SEPARATOR}");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0);
    assert_contains("is not a directory", result.stderr);
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copy_recursive_directory_to_missing_dest_with_trailing_slash(
    #[ignore] playground: Playground,
    #[case] progress_flag: &str,
) -> Result {
    playground.empty_file("a.txt")?;
    playground.at("day00", |day00| day00.empty_file("a.txt"))?;
    playground.dir("day01")?;
    playground.dir("day04")?;

    let cwd = playground.path();

    let code = format!("cp {progress_flag} -r day00 day02{MAIN_SEPARATOR}");
    let result: CompleteResult = test().cwd(cwd).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert!(cwd.join("day02").join("a.txt").exists());
    assert!(!cwd.join("day02").join("day00").exists());

    let code = format!("cp {progress_flag} -r day00 day04{MAIN_SEPARATOR}");
    let result: CompleteResult = test().cwd(cwd).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert!(cwd.join("day04").join("day00").join("a.txt").exists());

    for args in [
        "a.txt missing",
        "day00 day01 missing",
        "day00 a.txt",
        "day00 nope/new",
    ] {
        let code = format!("cp {progress_flag} -r {args}{MAIN_SEPARATOR}");
        let result: CompleteResult = test().cwd(cwd).run_with_data(RUNNER, code)?;
        assert_ne!(result.exit_code, 0, "{args}");
        assert_contains("is not a directory", result.stderr);
    }
    assert!(!cwd.join("missing").exists());
    assert!(!cwd.join("nope").exists());
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copy_recursive_directory_symlink_to_missing_dest_with_trailing_slash(
    #[ignore] playground: Playground,
    #[case] progress_flag: &str,
) -> Result {
    playground.at("src", |src| src.file("a.txt", "hello"))?;
    playground.dir("nested")?;
    playground.symlink("src", "link")?;

    let cwd = playground.path();

    let code = format!("cp {progress_flag} -r link nested/dest{MAIN_SEPARATOR}");
    let result: CompleteResult = test().cwd(cwd).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0);
    assert_contains("is not a directory", result.stderr);
    // `exists` alone would miss a dangling symlink created at the destination.
    assert!(fs::symlink_metadata(cwd.join("nested/dest")).is_err());

    let code =
        format!("cp {progress_flag} -r -l --no-dereference link nested/dest{MAIN_SEPARATOR}");
    let result: CompleteResult = test().cwd(cwd).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0);
    assert_contains("is not a directory", result.stderr);
    assert!(fs::symlink_metadata(cwd.join("nested/dest")).is_err());

    let code = format!("cp {progress_flag} -r -l link nested/dest{MAIN_SEPARATOR}");
    let result: CompleteResult = test().cwd(cwd).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    let dest = cwd.join("nested/dest");
    let dest_file = dest.join("a.txt");
    assert!(dest.is_dir() && !dest.is_symlink());
    assert!(dest_file.is_file() && !dest_file.is_symlink());
    assert!(!dest.join("link").exists());
    assert_hard_linked(cwd.join("src/a.txt"), dest_file)?;
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copy_dir_contains_symlink_ignored(
    #[case] progress_flag: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.at("tmp_dir", |tmp_dir| {
        tmp_dir.empty_file("hello_there")?;
        tmp_dir.empty_file("good_bye")?;
        tmp_dir.symlink("good_bye", "dangle_symlink")
    })?;

    // make symbolic link and copy.
    let code = format!("rm tmp_dir/good_bye; cp {progress_flag} -r tmp_dir tmp_dir_2");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    // check hello_there exists inside `tmp_dir_2`, and `dangle_symlink` don't exists inside `tmp_dir_2`.
    let expected = playground.path().join("tmp_dir_2");
    assert!(expected.join("hello_there").exists());
    // GNU cp will copy the broken symlink, so following their behavior
    // thus commenting out below
    // let path = expected.join("dangle_symlink");
    // assert!(!path.exists() && !path.is_symlink());
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copy_dir_contains_symlink(
    #[case] progress_flag: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.at("tmp_dir", |tmp_dir| {
        tmp_dir.empty_file("hello_there")?;
        tmp_dir.empty_file("good_bye")?;
        tmp_dir.symlink("good_bye", "dangle_symlink")
    })?;

    // make symbolic link and copy.
    let code = format!("rm tmp_dir/good_bye; cp {progress_flag} -r -n tmp_dir tmp_dir_2");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    // check hello_there exists inside `tmp_dir_2`, and `dangle_symlink` also exists inside `tmp_dir_2`.
    let expected = playground.path().join("tmp_dir_2");
    assert!(expected.join("hello_there").exists());
    let path = expected.join("dangle_symlink");
    assert!(path.is_symlink());
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copy_dir_symlink_file_body_not_changed(
    #[case] progress_flag: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.at("tmp_dir", |tmp_dir| {
        tmp_dir.empty_file("hello_there")?;
        tmp_dir.empty_file("good_bye")?;
        tmp_dir.symlink("good_bye", "dangle_symlink")
    })?;

    // make symbolic link and copy.
    let code = format!(
        "
                rm tmp_dir/good_bye
                cp {progress_flag} -r -n tmp_dir tmp_dir_2
                rm -r tmp_dir
                cp {progress_flag} -r -n tmp_dir_2 tmp_dir
                'hello_data' | save tmp_dir/good_bye
            "
    );
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    // check dangle_symlink in tmp_dir is no longer dangling.
    let expected_file = playground.path().join("tmp_dir").join("dangle_symlink");
    let actual = fs::read_to_string(expected_file)?;
    assert_contains("hello_data", actual);
    Ok(())
}

// error msg changes on coreutils
#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copy_identical_file(#[ignore] playground: Playground, #[case] progress_flag: &str) -> Result {
    playground.empty_file("same.txt")?;

    let code = format!("cp {progress_flag} same.txt same.txt");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;

    let msg = format!(
        "'{}' and '{}' are the same file",
        playground.path().join("same.txt").display(),
        playground.path().join("same.txt").display(),
    );
    // debug messages in CI
    if !result.stderr.contains(&msg) {
        panic!("stderr was: {}", result.stderr);
    }
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[ignore = "File name in progress bar not on uutils impl"]
#[nu_test_support::test]
#[deps(NU)]
fn copy_takes_names_from_find(
    #[ignore] playground: Playground,
    #[case] progress_flag: &str,
) -> Result {
    playground.empty_file("test.txt")?;

    let code = format!(
        "ls | find test | get name | cp {progress_flag} $in.0 success.txt; ls | find success | get name | get 0"
    );
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_eq!(result.stdout.trim(), "success.txt");
    Ok(())
}

//apparently on windows error msg is different, but linux(where i test) is fine.
//fix later FIXME
#[cfg(unix)]
#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copy_file_not_exists_dst(
    #[ignore] playground: Playground,
    #[case] progress_flag: &str,
) -> Result {
    playground.empty_file("valid.txt")?;
    let source = playground.path().join("valid.txt");
    let target = playground.path().join("invalid_dir").join("invalid_dir1");

    let code = format!(
        "cp {progress_flag} {source} {target}",
        source = source.display(),
        target = target.display()
    );
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_contains("invalid_dir1", &result.stderr);
    assert_contains("No such file or directory", &result.stderr);
    Ok(())
}

//again slightly different error message on windows on tests
// compared to linux
#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[ignore] //FIXME: This test needs to be re-enabled once uu_cp has fixed the bug
#[nu_test_support::test]
#[deps(NU)]
fn copy_file_with_read_permission(
    #[ignore] playground: Playground,
    #[case] progress_flag: &str,
) -> Result {
    playground.empty_file("valid.txt")?;
    playground.readonly_file("invalid_prem.txt", "")?;

    let code = format!("cp {progress_flag} valid.txt invalid_prem.txt");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0);
    assert_contains("invalid_prem.txt", &result.stderr);
    assert_contains("denied", &result.stderr);
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copies_file_symlink_without_dereferencing(
    #[case] progress_flag: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.empty_file("file")?;
    playground.symlink("file", "link_to_file")?;

    let code = format!("cp {progress_flag} --no-dereference link_to_file second_link_to_file");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    let second_link = playground.path().join("second_link_to_file");
    assert!(second_link.is_symlink());
    assert_eq!(fs::read_link(second_link)?, playground.path().join("file"));
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copies_directory_symlink_without_dereferencing(
    #[case] progress_flag: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.dir("dir")?;
    playground.symlink("dir", "link_to_dir")?;

    let code = format!("cp {progress_flag} -P link_to_dir second_link_to_dir");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    let second_link = playground.path().join("second_link_to_dir");
    assert!(second_link.is_symlink());
    assert_eq!(fs::read_link(second_link)?, playground.path().join("dir"));
    Ok(())
}

// uutils/coreutils copy tests
static TEST_EXISTING_FILE: &str = "existing_file.txt";
static TEST_HELLO_WORLD_SOURCE: &str = "hello_world.txt";
static TEST_HELLO_WORLD_DEST: &str = "copy_of_hello_world.txt";
static TEST_HOW_ARE_YOU_SOURCE: &str = "how_are_you.txt";
static TEST_HOW_ARE_YOU_DEST: &str = "hello_dir/how_are_you.txt";
static TEST_COPY_TO_FOLDER: &str = "hello_dir/";
static TEST_COPY_TO_FOLDER_FILE: &str = "hello_dir/hello_world.txt";
static TEST_COPY_FROM_FOLDER: &str = "hello_dir_with_file/";
static TEST_COPY_FROM_FOLDER_FILE: &str = "hello_dir_with_file/hello_world.txt";
static TEST_COPY_TO_FOLDER_NEW: &str = "hello_dir_new";
static TEST_COPY_TO_FOLDER_NEW_FILE: &str = "hello_dir_new/hello_world.txt";

#[test]
fn test_cp_cp(playground: Playground) -> Result {
    let src = FIXTURES.join("cp").join(TEST_HELLO_WORLD_SOURCE);

    // Get the hash of the file content to check integrity after copy.
    let src_hash = file_hash(&src)?;

    let () = test()
        .cwd(playground.path())
        .run(format!("cp `{}` {TEST_HELLO_WORLD_DEST}", src.display(),))?;

    assert!(playground.path().join(TEST_HELLO_WORLD_DEST).exists());

    // Get the hash of the copied file content to check against first_hash.
    let after_cp_hash = file_hash(playground.path().join(TEST_HELLO_WORLD_DEST))?;
    assert_eq!(src_hash, after_cp_hash);
    Ok(())
}

#[test]
#[serial]
fn test_cp_existing_target(playground: Playground) -> Result {
    let src = FIXTURES.join("cp").join(TEST_HELLO_WORLD_SOURCE);
    let existing = FIXTURES.join("cp").join(TEST_EXISTING_FILE);

    // Get the hash of the file content to check integrity after copy.
    let src_hash = file_hash(&src)?;

    // Copy existing file to destination, so that it exists for the test
    let () = test()
        .cwd(playground.path())
        .run(format!("cp `{}` {TEST_EXISTING_FILE}", existing.display(),))?;

    // At this point the src and existing files should be different
    assert!(playground.path().join(TEST_EXISTING_FILE).exists());

    // Now for the test
    let () = test()
        .cwd(playground.path())
        .run(format!("cp `{}` {TEST_EXISTING_FILE}", src.display(),))?;

    assert!(playground.path().join(TEST_EXISTING_FILE).exists());

    // Get the hash of the copied file content to check against first_hash.
    let after_cp_hash = file_hash(playground.path().join(TEST_EXISTING_FILE))?;
    assert_eq!(src_hash, after_cp_hash);
    Ok(())
}

#[test]
fn test_cp_multiple_files(playground: Playground) -> Result {
    let src1 = FIXTURES.join("cp").join(TEST_HELLO_WORLD_SOURCE);
    let src2 = FIXTURES.join("cp").join(TEST_HOW_ARE_YOU_SOURCE);

    // Get the hash of the file content to check integrity after copy.
    let src1_hash = file_hash(&src1)?;
    let src2_hash = file_hash(&src2)?;

    //Create target directory
    playground.dir(TEST_COPY_TO_FOLDER)?;

    // Start test
    let () = test().cwd(playground.path()).run(format!(
        "cp `{}` `{}` {TEST_COPY_TO_FOLDER}",
        src1.display(),
        src2.display(),
    ))?;

    assert!(playground.path().join(TEST_COPY_TO_FOLDER).exists());

    // Get the hash of the copied file content to check against first_hash.
    let after_cp_1_hash = file_hash(playground.path().join(TEST_COPY_TO_FOLDER_FILE))?;
    let after_cp_2_hash = file_hash(playground.path().join(TEST_HOW_ARE_YOU_DEST))?;
    assert_eq!(src1_hash, after_cp_1_hash);
    assert_eq!(src2_hash, after_cp_2_hash);
    Ok(())
}

#[test]
fn test_cp_recurse(playground: Playground) -> Result {
    // Create the relevant target directories
    playground.dir(TEST_COPY_FROM_FOLDER)?;
    playground.dir(TEST_COPY_TO_FOLDER_NEW)?;
    let src = FIXTURES.join("cp").join(TEST_COPY_FROM_FOLDER_FILE);

    let src_hash = file_hash(src)?;
    // Start test
    let () = test().cwd(FIXTURES.join("cp")).run(format!(
        "cp -r {TEST_COPY_FROM_FOLDER}* `{}`",
        playground.path().join(TEST_COPY_TO_FOLDER_NEW).display()
    ))?;
    let after_cp_hash = file_hash(playground.path().join(TEST_COPY_TO_FOLDER_NEW_FILE))?;
    assert_eq!(src_hash, after_cp_hash);
    Ok(())
}

#[test]
fn test_cp_with_dirs(playground: Playground) -> Result {
    let src = FIXTURES.join("cp").join(TEST_HELLO_WORLD_SOURCE);
    let src_hash = file_hash(&src)?;

    //Create target directory
    playground.dir(TEST_COPY_TO_FOLDER)?;
    // Start test
    let () = test()
        .cwd(playground.path())
        .run(format!("cp `{}` {TEST_COPY_TO_FOLDER}", src.display(),))?;
    let after_cp_hash = file_hash(playground.path().join(TEST_COPY_TO_FOLDER_FILE))?;
    assert_eq!(src_hash, after_cp_hash);

    // Other way around
    playground.dir(TEST_COPY_FROM_FOLDER)?;
    let src2 = FIXTURES.join("cp").join(TEST_COPY_FROM_FOLDER_FILE);
    let src2_hash = file_hash(&src2)?;
    let () = test()
        .cwd(playground.path())
        .run(format!("cp `{}` {TEST_HELLO_WORLD_DEST}", src2.display(),))?;
    let after_cp_2_hash = file_hash(playground.path().join(TEST_HELLO_WORLD_DEST))?;
    assert_eq!(src2_hash, after_cp_2_hash);
    Ok(())
}
#[cfg(not(windows))]
#[test]
fn test_cp_arg_force(playground: Playground) -> Result {
    let src = FIXTURES.join("cp").join(TEST_HELLO_WORLD_SOURCE);
    let src_hash = file_hash(&src)?;
    playground.readonly_file("invalid_prem.txt", "")?;

    let () = test().cwd(playground.path()).run(format!(
        "cp `{}` --force {}",
        src.display(),
        "invalid_prem.txt"
    ))?;
    let after_cp_hash = file_hash(playground.path().join("invalid_prem.txt"))?;
    // Check content was copied by the use of --force
    assert_eq!(src_hash, after_cp_hash);
    Ok(())
}

#[test]
#[deps(NU)]
fn test_cp_directory_to_itself_disallowed(playground: Playground) -> Result {
    playground.dir("d")?;
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run_with_data(RUNNER, "cp -r d d")?;
    assert_contains("cannot copy a directory", result.stderr);
    Ok(())
}

#[test]
#[deps(NU)]
fn test_cp_nested_directory_to_itself_disallowed(playground: Playground) -> Result {
    playground.dir("a")?;
    playground.dir("a/b")?;
    playground.dir("a/b/c")?;
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run_with_data(RUNNER, format!("cp -r {} {}", "a/b", "a/b/c"))?;
    assert_contains("cannot copy a directory", result.stderr);
    Ok(())
}

#[cfg(not(windows))]
#[test]
#[deps(NU)]
fn test_cp_same_file_force(playground: Playground) -> Result {
    playground.empty_file("f")?;
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run_with_data(RUNNER, format!("cp --force {} {}", "f", "f"))?;
    let path = playground.path().join("f");
    assert_contains(
        format!(
            "'{}' and '{}' are the same file",
            path.display(),
            path.display()
        ),
        result.stderr,
    );
    assert!(!playground.path().join("f~").exists());
    Ok(())
}

#[test]
#[serial]
fn test_cp_arg_no_clobber(playground: Playground) -> Result {
    let src = FIXTURES.join("cp").join(TEST_HELLO_WORLD_SOURCE);
    let target = FIXTURES.join("cp").join(TEST_HOW_ARE_YOU_SOURCE);
    let target_hash = file_hash(&target)?;

    let () = test().cwd(playground.path()).run(format!(
        "cp {} {} --no-clobber",
        src.display(),
        target.display()
    ))?;
    let after_cp_hash = file_hash(target)?;
    // Check content was not clobbered
    assert_eq!(after_cp_hash, target_hash);
    Ok(())
}

#[test]
#[serial]
fn test_cp_arg_no_clobber_twice(playground: Playground) -> Result {
    playground.file("source.txt", "fake data")?;
    playground.file("source_with_body.txt", "some-body")?;
    let () = test()
        .cwd(playground.path())
        .run(format!("cp --no-clobber {} {}", "source.txt", "dest.txt"))?;
    assert!(playground.path().join("dest.txt").exists());

    let () = test().cwd(playground.path()).run(format!(
        "cp --no-clobber {} {}",
        "source_with_body.txt", "dest.txt"
    ))?;
    // Should have same contents of original empty file as --no-clobber should not overwrite dest.txt
    assert_eq!(
        fs::read_to_string(playground.path().join("dest.txt"))?,
        "fake data"
    );
    Ok(())
}

#[test]
#[deps(NU)]
fn test_cp_debug_default(playground: Playground) -> Result {
    let src = FIXTURES.join("cp").join(TEST_HELLO_WORLD_SOURCE);

    let actual: CompleteResult = test().cwd(playground.path()).run_with_data(
        RUNNER,
        format!("cp --debug `{}` {TEST_HELLO_WORLD_DEST}", src.display()),
    )?;

    #[cfg(target_os = "macos")]
    if !actual
        .stdout
        .contains("copy offload: unknown, reflink: unsupported, sparse detection: unsupported")
    {
        panic!("Failure: stdout was \n{}", actual.stdout);
    }

    #[cfg(target_os = "linux")]
    if !actual
        .stdout
        .contains("copy offload: yes, reflink: unsupported, sparse detection: no")
    {
        panic!("Failure: stdout was \n{}", actual.stdout);
    }

    #[cfg(target_os = "freebsd")]
    if !actual
        .stdout
        .contains("copy offload: unsupported, reflink: unsupported, sparse detection: unsupported")
    {
        panic!("Failure: stdout was \n{}", actual.stdout);
    }

    #[cfg(windows)]
    if !actual
        .stdout
        .contains("copy offload: unsupported, reflink: unsupported, sparse detection: unsupported")
    {
        panic!("Failure: stdout was \n{}", actual.stdout);
    }
    Ok(())
}

#[test]
#[deps(NU)]
fn test_cp_verbose_default(playground: Playground) -> Result {
    let src = FIXTURES.join("cp").join(TEST_HELLO_WORLD_SOURCE);

    let actual: CompleteResult = test().cwd(playground.path()).run_with_data(
        RUNNER,
        format!("cp --verbose `{}` {TEST_HELLO_WORLD_DEST}", src.display()),
    )?;
    assert_contains(
        format!(
            "'{}' -> '{}'",
            src.display(),
            playground.path().join(TEST_HELLO_WORLD_DEST).display()
        ),
        actual.stdout,
    );
    Ok(())
}

#[test]
#[deps(NU)]
fn test_cp_verbose_and_debug_in_background_job(playground: Playground) -> Result {
    let src = FIXTURES.join("cp").join(TEST_HELLO_WORLD_SOURCE);
    let verbose_dst = "verbose_dst.txt";
    let debug_dst = "debug_dst.txt";

    let code = format!(
        r#"
            let j1 = job spawn {{ cp -v `{src}` {verbose_dst} }}
            for _ in 0..250 {{
                if (job list | where id == $j1 | is-empty) {{
                    break
                }}
                sleep 20ms
            }}
            if (job list | where id == $j1 | is-not-empty) {{
                error make {{ msg: "timed out waiting for verbose cp job" }}
            }}

            let j2 = job spawn {{ cp --debug `{src}` {debug_dst} }}
            for _ in 0..250 {{
                if (job list | where id == $j2 | is-empty) {{
                    break
                }}
                sleep 20ms
            }}
            if (job list | where id == $j2 | is-not-empty) {{
                error make {{ msg: "timed out waiting for debug cp job" }}
            }}
        "#,
        src = src.display(),
    );

    let actual: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(actual.exit_code, 0, "stderr: {}", actual.stderr);

    assert_contains(
        format!(
            "'{}' -> '{}'",
            src.display(),
            playground.path().join(verbose_dst).display()
        ),
        &actual.stdout,
    );
    assert_contains(
        format!(
            "'{}' -> '{}'",
            src.display(),
            playground.path().join(debug_dst).display()
        ),
        &actual.stdout,
    );
    assert_contains("copy offload:", &actual.stdout);
    Ok(())
}

#[test]
fn test_cp_only_source_no_dest(playground: Playground) -> Result {
    let src = FIXTURES.join("cp").join(TEST_HELLO_WORLD_SOURCE);
    let err = test()
        .cwd(playground.path())
        .run(format!("cp {}", src.display(),))
        .expect_shell_error()?;
    let msg = err.generic_msg()?;
    assert_contains("Missing destination path operand after", &msg);
    assert_contains(TEST_HELLO_WORLD_SOURCE, &msg);
    Ok(())
}

#[test]
fn test_cp_with_vars(playground: Playground) -> Result {
    playground.empty_file("input")?;
    let () = test()
        .cwd(playground.path())
        .run("let src = 'input'; let dst = 'target'; cp $src $dst")?;
    assert!(playground.path().join("target").exists());
    Ok(())
}

#[test]
fn test_cp_destination_after_cd(playground: Playground) -> Result {
    playground.dir("test")?;
    playground.empty_file("test/file.txt")?;
    let () = test().cwd(playground.path()).run(
        // Defining variable avoid path expansion of cp argument.
        // If argument was not expanded ucp wrapper should do it
        "cd test; let file = 'copy.txt'; cp file.txt $file",
    )?;
    assert!(playground.path().join("test").join("copy.txt").exists());
    Ok(())
}

#[rstest]
#[case("a]c")]
#[case("a[c")]
#[case("a[bc]d")]
#[case("a][c")]
#[cfg_attr(windows, ignore)]
#[case("'a]?c'")]
#[cfg_attr(windows, ignore)]
#[case("'a*.?c'")]
fn copies_files_with_glob_metachars(
    #[ignore] playground: Playground,
    #[case] src_name: &str,
) -> Result {
    playground.file(src_name, "What is the sound of one hand clapping?")?;

    let src = playground.path().join(src_name);

    let () = test()
        .cwd(playground.path())
        .run(format!("cp '{}' {TEST_HELLO_WORLD_DEST}", src.display(),))?;

    assert!(playground.path().join(TEST_HELLO_WORLD_DEST).exists());
    Ok(())
}

#[rstest]
#[case("a]c")]
#[case("a[c")]
#[case("a[bc]d")]
#[case("a][c")]
#[cfg_attr(windows, ignore)]
#[case("'a]?c'")]
#[cfg_attr(windows, ignore)]
#[case("'a*.?c'")]
fn copies_files_with_glob_metachars_when_input_are_variables(
    #[ignore] playground: Playground,
    #[case] src_name: &str,
) -> Result {
    playground.file(src_name, "What is the sound of one hand clapping?")?;

    let src = playground.path().join(src_name);

    let () = test().cwd(playground.path()).run(format!(
        "let f = '{}'; cp $f {TEST_HELLO_WORLD_DEST}",
        src.display(),
    ))?;

    assert!(playground.path().join(TEST_HELLO_WORLD_DEST).exists());
    Ok(())
}

#[cfg(not(windows))]
#[test]
fn test_cp_preserve_timestamps(playground: Playground) -> Result {
    // Preserve timestamp and mode

    playground.empty_file("file.txt")?;
    let code = "
        chmod +x file.txt
        cp --preserve [ mode timestamps ] file.txt other.txt
        
        let old_attrs = ls -l file.txt | get 0 | select mode accessed modified
        let new_attrs = ls -l other.txt | get 0 | select mode accessed modified
        
        $old_attrs == $new_attrs
    ";

    test()
        .cwd(playground.path())
        .inherit_path()
        .run(code)
        .expect_value_eq(true)
}

#[cfg(not(windows))]
#[test]
fn test_cp_preserve_only_timestamps(playground: Playground) -> Result {
    // Preserve timestamps and discard all other attributes including mode

    playground.empty_file("file.txt")?;
    let code = "
        chmod +x file.txt
        cp --preserve [ timestamps ] file.txt other.txt
        
        let old_attrs = ls -l file.txt | get 0 | select mode accessed modified
        let new_attrs = ls -l other.txt | get 0 | select mode accessed modified
        
        [
            (($old_attrs | select mode) != ($new_attrs | select mode)),
            (($old_attrs | select accessed modified) == ($new_attrs | select accessed modified)),
        ]
    ";

    test()
        .cwd(playground.path())
        .inherit_path()
        .run(code)
        .expect_value_eq([true, true])
}

#[cfg(not(windows))]
#[test]
fn test_cp_preserve_nothing(playground: Playground) -> Result {
    // Preserve no attributes

    playground.empty_file("file.txt")?;
    let code = "
        chmod +x file.txt
        cp --preserve [] file.txt other.txt
        
        let old_attrs = ls -l file.txt | get 0 | select mode accessed modified
        let new_attrs = ls -l other.txt | get 0 | select mode accessed modified
        
        $old_attrs != $new_attrs
    ";

    test()
        .cwd(playground.path())
        .inherit_path()
        .run(code)
        .expect_value_eq(true)
}

#[test]
fn test_cp_inside_glob_metachars_dir(playground: Playground) -> Result {
    let sub_dir = "test[]";
    playground.file("test[]/test_file.txt", "hello")?;

    let () = test()
        .cwd(playground.path().join(sub_dir))
        .run("cp test_file.txt ../")?;

    assert!(
        playground
            .path()
            .join(sub_dir)
            .join("test_file.txt")
            .exists()
    );
    assert!(playground.path().join("test_file.txt").exists());
    Ok(())
}

#[cfg(not(windows))]
#[test]
#[deps(NU)]
fn test_cp_to_customized_home_directory(playground: Playground) -> Result {
    playground.empty_file("test_file.txt")?;
    let code = "mkdir test; cp test_file.txt ~/test/";
    let result: CompleteResult = test()
        .cwd(playground.path())
        .env("HOME", playground.path())
        .run_with_data("nu -n -c $in | complete", code)?;

    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert!(playground.path().join("test/test_file.txt").exists());
    Ok(())
}

#[test]
fn cp_with_tilde(playground: Playground) -> Result {
    playground.at("~tilde", |tilde| {
        tilde.empty_file("f1.txt")?;
        tilde.empty_file("f2.txt")?;
        tilde.empty_file("f3.txt")
    })?;
    playground.dir("~tilde2")?;
    // cp directory
    test()
        .cwd(playground.path())
        .run("let f = '~tilde'; cp -r $f '~tilde2'; ls '~tilde2/~tilde' | length")
        .expect_value_eq(3)?;

    // cp file
    let () = test().cwd(playground.path()).run("cp '~tilde/f1.txt' ./")?;
    assert!(playground.path().join("~tilde/f1.txt").exists());
    assert!(playground.path().join("f1.txt").exists());

    // pass variable
    let () = test()
        .cwd(playground.path())
        .run("let f = '~tilde/f2.txt'; cp $f ./")?;
    assert!(playground.path().join("~tilde/f2.txt").exists());
    assert!(playground.path().join("f2.txt").exists());
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn copy_file_with_update_flag(
    #[ignore] playground: Playground,
    #[case] progress_flag: &str,
) -> Result {
    playground.empty_file("valid.txt")?;
    playground.file("newer_valid.txt", "body")?;

    let code = format!("cp {progress_flag} -u valid.txt newer_valid.txt; open newer_valid.txt");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_eq!(result.stdout.trim(), "body");

    // create a file after assert to make sure that newest_valid.txt is newest
    std::thread::sleep(std::time::Duration::from_secs(1));
    playground.file("newest_valid.txt", "newest_body")?;
    let code = format!("cp {progress_flag} -u newest_valid.txt valid.txt; open valid.txt");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_eq!(result.stdout.trim(), "newest_body");

    // when destination doesn't exist
    let code =
        format!("cp {progress_flag} -u newest_valid.txt des_missing.txt; open des_missing.txt");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_eq!(result.stdout.trim(), "newest_body");
    Ok(())
}

#[test]
fn cp_with_cd(playground: Playground) -> Result {
    playground.file("tmp_dir/file.txt", "body")?;

    test()
        .cwd(playground.path())
        .run("do { cd tmp_dir; let f = 'file.txt'; cp $f .. }; open file.txt")
        .expect_value_eq("body")
}

#[test]
fn test_cp_wildcards(playground: Playground) -> Result {
    let sub_dir = "test[]";
    playground.file("test[]/.a", "hello")?;

    let err = test()
        .cwd(playground.path().join(sub_dir))
        .run("cp * ../")
        .expect_shell_error()?;
    // by default, wildcard don't match dot files.
    assert_contains("FileNotFound", format!("{err:?}"));
    assert!(playground.path().join(sub_dir).join(".a").exists());
    assert!(!playground.path().join(".a").exists());

    // unless `-a` flag is provided.
    let () = test()
        .cwd(playground.path().join(sub_dir))
        .run("cp -a * ../")?;
    // by default, wildcard don't match dot files.
    assert!(playground.path().join(sub_dir).join(".a").exists());
    assert!(playground.path().join(".a").exists());
    Ok(())
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
fn cp_literal_directory_with_recursive_flag(playground: Playground) -> Result {
    playground.empty_file("subdir/test.txt")?;
    playground.dir("dest")?;

    let () = test()
        .cwd(playground.path())
        .run("cp subdir dest --recursive")?;

    assert!(playground.path().join("dest/subdir/test.txt").exists());
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn links_file_with_link_flag(
    #[case] progress_flag: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file("original.txt", "original content")?;

    let code = format!("cp {progress_flag} -l original.txt linked.txt");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert_eq!(
        fs::read_to_string(playground.path().join("linked.txt"))?,
        "original content"
    );
    assert_hard_linked(
        playground.path().join("original.txt"),
        playground.path().join("linked.txt"),
    )?;
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn links_files_recursively_with_link_flag(
    #[case] progress_flag: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.at("dir_a", |dir| {
        dir.file("first.txt", "first")?;
        dir.file("nested/second.txt", "second")?;
        dir.symlink("first.txt", "file_link")
    })?;

    let code = format!("cp {progress_flag} -l -r dir_a dir_b");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    // Symlinks inside the tree are followed, so `file_link` in dir_b is a
    // regular file hard-linked to the target, not a symlink.
    let followed = playground.path().join("dir_b/file_link");
    assert!(followed.is_file() && !followed.is_symlink());
    for file in ["first.txt", "nested/second.txt", "file_link"] {
        assert_hard_linked(
            playground.path().join("dir_a").join(file),
            playground.path().join("dir_b").join(file),
        )?;
    }
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn errors_linking_over_existing_file(
    #[case] progress_flag: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file("a.txt", "source")?;
    playground.file("b.txt", "existing")?;

    // uu_cp reports the failed link and returns NotAllFilesCopied; nu's cp wrapper
    // must turn that into a shell error so the command exits non-zero.
    let code = format!("cp {progress_flag} -l a.txt b.txt");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_contains("cannot create hard link", result.stderr);
    assert_eq!(
        fs::read_to_string(playground.path().join("b.txt"))?,
        "existing"
    );

    // With -f the existing destination is replaced by a hard link.
    let code = format!("cp {progress_flag} -lf a.txt b.txt");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_hard_linked(
        playground.path().join("a.txt"),
        playground.path().join("b.txt"),
    )?;
    Ok(())
}

#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn errors_on_link_and_update_combination(
    #[case] progress_flag: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file("a.txt", "source")?;
    playground.file("b.txt", "existing")?;

    let code = format!("cp {progress_flag} -lu a.txt b.txt");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0);
    assert_contains("cannot be used with", result.stderr);
    Ok(())
}

// Regression test for uutils/coreutils#15087: uu_cp used to chmod the
// destination after creating the hard link, which also changed the
// source's mode since they share an inode. Fixed by uutils/coreutils#15088.
#[cfg(unix)]
#[rstest]
#[case::without_progress("")]
#[case::with_progress("--progress")]
#[nu_test_support::test]
#[deps(NU)]
fn linking_does_not_change_source_mode(
    #[case] progress_flag: &str,
    #[ignore] playground: Playground,
) -> Result {
    use std::os::unix::fs::PermissionsExt;

    playground.file("a.txt", "source")?;
    playground.file("b.txt", "existing")?;

    let source = playground.path().join("a.txt");
    fs::set_permissions(&source, fs::Permissions::from_mode(0o755))?;
    fs::set_permissions(
        playground.path().join("b.txt"),
        fs::Permissions::from_mode(0o600),
    )?;

    let code = format!("cp {progress_flag} -lf a.txt b.txt");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert_eq!(fs::metadata(&source)?.permissions().mode() & 0o777, 0o755);
    Ok(())
}

#[rstest]
#[case::dot(".", "cp -r src/. dst")]
#[case::quoted(".", "cp -r 'src/.' dst")]
#[case::trailing_separator(".", "cp -r src/./ dst")]
#[case::parent_of_subdirectory(".", "cp -r src/sub/.. dst")]
#[case::new_destination(".", "cp -r src/. new; mv new/* new/.hidden dst")]
#[case::current_directory("src", "cp -r . ../dst")]
#[case::parent_directory("src/sub", "cp -r .. ../../dst")]
#[case::ndots("src/sub/deep", "cp -r ... ../../../dst")]
#[case::quoted_ndots("src/sub/deep", "cp -r '...' ../../../dst")]
#[nu_test_support::test]
fn copies_directory_contents_for_source_ending_with_dots(
    #[case] cwd: &str,
    #[case] command: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file("src/.hidden", "hidden")?;
    playground.file("src/sub/a.txt", "a")?;
    playground.dir("src/sub/deep")?;
    playground.dir("dst")?;

    let () = test().cwd(playground.path().join(cwd)).run(command)?;

    let dst = playground.path().join("dst");
    assert_eq!(fs::read_to_string(dst.join(".hidden"))?, "hidden");
    assert_eq!(fs::read_to_string(dst.join("sub/a.txt"))?, "a");
    assert_eq!(fs::read_dir(&dst)?.count(), 2);
    Ok(())
}

#[rstest]
#[case::declined("n", "old")]
#[case::confirmed("y", "new")]
#[nu_test_support::test]
#[deps(NU)]
fn interactive_recursive_copy_asks_only_about_existing_files(
    #[ignore] playground: Playground,
    #[case] answer: &str,
    #[case] expected: &str,
) -> Result {
    let root = playground.path();
    fs::create_dir_all(root.join("src/sub"))?;
    fs::create_dir_all(root.join("dst/src/sub"))?;
    fs::write(root.join("src/sub/existing"), "new")?;
    fs::write(root.join("src/sub/missing"), "new")?;
    fs::write(root.join("dst/src/sub/existing"), "old")?;

    let code = format!(r#""{answer}\n" | nu -n -c "cp -i -r src dst" | complete"#);
    let result: CompleteResult = test().cwd(root).run(code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_eq!(result.stderr.matches("overwrite").count(), 1);
    let copied = root.join("dst/src/sub");
    assert_eq!(fs::read_to_string(copied.join("existing"))?, expected);
    assert_eq!(fs::read_to_string(copied.join("missing"))?, "new");
    Ok(())
}

// `cp -i -r` copies each confirmed file with its own `uu_cp` call. That has to work like one call
// for the whole tree.
#[cfg(unix)]
#[nu_test_support::test]
#[deps(NU)]
fn interactive_recursive_copy_replaces_special_files(playground: Playground) -> Result {
    use std::os::unix::fs::{FileTypeExt, symlink};
    let root = playground.path();
    for dir in ["src", "dst/src", "new", "old"] {
        fs::create_dir_all(root.join(dir))?;
    }
    symlink(root.join("new"), root.join("src/link"))?;
    symlink(root.join("old"), root.join("dst/src/link"))?;
    fs::write(root.join("dst/src/fifo"), "old")?;

    let made = std::process::Command::new("mkfifo")
        .arg(root.join("src/fifo"))
        .status()?;
    assert!(made.success());

    let code = r#""y\ny\n" | nu -n -c "cp -i -r src dst" | complete"#;
    let result: CompleteResult = test().cwd(root).run(code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_eq!(fs::read_link(root.join("dst/src/link"))?, root.join("new"));
    let fifo = fs::symlink_metadata(root.join("dst/src/fifo"))?;
    assert!(fifo.file_type().is_fifo());
    Ok(())
}

#[cfg(unix)]
#[nu_test_support::test]
#[deps(NU)]
fn interactive_recursive_copy_does_not_follow_links_in_the_destination(
    playground: Playground,
) -> Result {
    let root = playground.path();
    for dir in ["src/sub", "dst/src", "outside"] {
        fs::create_dir_all(root.join(dir))?;
    }
    fs::write(root.join("src/sub/file"), "new")?;
    fs::write(root.join("outside/file"), "old")?;
    std::os::unix::fs::symlink(root.join("outside"), root.join("dst/src/sub"))?;

    let result: CompleteResult = test()
        .cwd(root)
        .run(r#""y\n" | nu -n -c "cp -i -r src dst" | complete"#)?;
    assert!(!result.stderr.contains("overwrite '"), "{}", result.stderr);
    assert_eq!(fs::read_to_string(root.join("outside/file"))?, "old");
    Ok(())
}

// Both sources end up at `out/sub`, so the second one meets the link that the first one created.
#[cfg(unix)]
#[rstest]
#[case::same_name("sub", "sub")]
#[case::other_case("Sub", "sub")]
#[case::other_unicode_form("caf\u{e9}", "cafe\u{301}")]
#[case::folds_to_ascii("stra\u{df}e", "strasse")]
#[nu_test_support::test]
#[deps(NU)]
fn recursive_copy_does_not_write_through_a_link_it_created(
    #[ignore] playground: Playground,
    #[case] first: &str,
    #[case] second: &str,
) -> Result {
    let root = playground.path();
    let (first, second) = (format!("a/{first}"), format!("b/{second}"));
    for dir in [&first, &second, "out"] {
        fs::create_dir_all(root.join(dir))?;
    }
    fs::write(root.join("outside"), "precious")?;
    fs::write(root.join(&second).join("l"), "B")?;
    std::os::unix::fs::symlink(root.join("outside"), root.join(&first).join("l"))?;

    let code = format!("cp -r '{first}' '{second}' out");
    let _: CompleteResult = test().cwd(root).run_with_data(RUNNER, code)?;
    assert_eq!(fs::read_to_string(root.join("outside"))?, "precious");
    Ok(())
}

#[rstest]
#[case::cp("cp")]
#[case::mv("mv")]
#[nu_test_support::test]
#[deps(NU)]
fn interactive_update_asks_only_about_older_destinations(
    #[ignore] playground: Playground,
    #[case] command: &str,
) -> Result {
    let root = playground.path();
    fs::create_dir(root.join("out"))?;
    let write = |file: &str, seconds| -> std::io::Result<()> {
        fs::write(root.join(file), file)?;
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        fs::File::options()
            .write(true)
            .open(root.join(file))?
            .set_modified(time)
    };
    write("a", 100)?;
    write("b", 300)?;
    write("out/a", 200)?;
    write("out/b", 200)?;

    let code = format!(r#""y\n" | nu -n -c "{command} -i -u a b out" | complete"#);
    let result: CompleteResult = test().cwd(root).run(code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_eq!(result.stderr.matches("overwrite").count(), 1);
    assert_eq!(fs::read_to_string(root.join("out/a"))?, "out/a");
    assert_eq!(fs::read_to_string(root.join("out/b"))?, "b");
    Ok(())
}

// `sub/file` already is the link that this asks for. `uu_cp` would remove it before linking to it.
#[test]
#[deps(NU)]
fn interactive_link_keeps_a_file_that_is_already_there(playground: Playground) -> Result {
    let root = playground.path();
    let file = root.join("sub/file");
    fs::create_dir(root.join("sub"))?;
    fs::write(&file, "keep")?;
    let writable = fs::metadata(&file)?.permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&file, read_only)?;

    let result: CompleteResult = test()
        .cwd(root)
        .run(r#""n\n" | nu -n -c "cp -i -f -l sub/file sub" | complete"#)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_eq!(fs::read_to_string(&file)?, "keep");
    fs::set_permissions(&file, writable)?;
    Ok(())
}

// Going on after an error like a full disk would empty every file that the user confirms.
#[cfg(unix)]
#[test]
#[deps(NU)]
fn interactive_recursive_copy_stops_at_the_first_error(playground: Playground) -> Result {
    let root = playground.path();
    fs::create_dir(root.join("src"))?;
    for name in ["a", "b", "c", "missing"] {
        fs::write(root.join("src").join(name), "new")?;
    }
    for name in ["a", "b", "c"] {
        fs::create_dir_all(root.join("dst/src").join(name))?;
    }

    let result: CompleteResult = test()
        .cwd(root)
        .run(r#""" | nu -n -c "cp -i -r src dst" | complete"#)?;
    assert_ne!(result.exit_code, 0);
    let errors = result.stderr.matches("Is a directory").count();
    assert_eq!(errors, 1, "stderr: {}", result.stderr);
    assert!(!root.join("dst/src/missing").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn interactive_recursive_copy_goes_on_after_a_permission_error(playground: Playground) -> Result {
    let root = playground.path();
    fs::create_dir(root.join("src"))?;
    fs::create_dir_all(root.join("dst/src"))?;
    for name in ["a", "b", "c", "missing"] {
        fs::write(root.join("src").join(name), "new")?;
    }
    for name in ["a", "b", "c"] {
        fs::write(root.join("dst/src").join(name), "old")?;
    }
    let denied = root.join("dst/src/b");
    let writable = fs::metadata(&denied)?.permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&denied, read_only)?;

    let result: CompleteResult = test()
        .cwd(root)
        .run(r#""y\ny\ny\n" | nu -n -c "cp -i -r src dst" | complete"#)?;
    assert_ne!(result.exit_code, 0);
    assert_eq!(fs::read_to_string(&denied)?, "old");
    for name in ["a", "c", "missing"] {
        let copied = fs::read_to_string(root.join("dst/src").join(name))?;
        assert_eq!(copied, "new", "{name}, stderr: {}", result.stderr);
    }
    fs::set_permissions(&denied, writable)?;
    Ok(())
}

// `uu_cp` has to copy `sub` in one call, because two of its files meet the same existing file. Its
// prompt reads a line and nushell's a key, so the Enter after a `y` would answer the next prompt.
#[test]
#[deps(NU)]
fn interactive_copy_never_mixes_two_kinds_of_prompt(playground: Playground) -> Result {
    let root = playground.path();
    for dir in ["sub", "out/sub"] {
        fs::create_dir_all(root.join(dir))?;
    }
    for file in ["one", "sub/a", "sub/b", "out/one", "out/sub/a"] {
        fs::write(root.join(file), file)?;
    }
    fs::hard_link(root.join("out/sub/a"), root.join("out/sub/b"))?;

    let result: CompleteResult = test()
        .cwd(root)
        .run(r#""y\ny\ny\n" | nu -n -c "cp -i -r one sub out" | complete"#)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_eq!(result.stderr.matches("overwrite").count(), 3);
    assert!(!result.stderr.contains("cp: "), "{}", result.stderr);
    Ok(())
}

// On a drive with short names, `out/LONGFI~1` is the folder that the first source just created.
#[cfg(windows)]
#[test]
#[deps(NU)]
fn recursive_copy_does_not_write_through_a_link_by_its_short_name(
    playground: Playground,
) -> Result {
    let root = playground.path();
    for dir in ["a/longfilename1", "b", "out"] {
        fs::create_dir_all(root.join(dir))?;
    }
    fs::write(root.join("outside"), "precious")?;
    let link = root.join("a/longfilename1/l");
    let has_short_names = root.join("a/LONGFI~1").exists();
    if !has_short_names || std::os::windows::fs::symlink_file(root.join("outside"), link).is_err() {
        return Ok(());
    }
    fs::create_dir(root.join("b/LONGFI~1"))?;
    fs::write(root.join("b/LONGFI~1/l"), "B")?;

    let code = "cp -r a/longfilename1 `b/LONGFI~1` out";
    let _: CompleteResult = test().cwd(root).run_with_data(RUNNER, code)?;
    assert_eq!(fs::read_to_string(root.join("outside"))?, "precious");
    Ok(())
}

#[cfg(unix)]
#[rstest]
#[case::cp("cp")]
#[case::mv("mv")]
#[nu_test_support::test]
#[deps(NU)]
fn overwrite_prompt_escapes_the_name_and_shows_a_read_only_mode(
    #[ignore] playground: Playground,
    #[case] command: &str,
) -> Result {
    use std::os::unix::fs::PermissionsExt;
    let root = playground.path();
    fs::create_dir(root.join("out"))?;
    fs::write(root.join("a\u{1b}[31m"), "new")?;
    let dest = root.join("out/a\u{1b}[31m");
    fs::write(&dest, "old")?;
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o444))?;

    let code = format!(r#""n\n" | nu -n -c "{command} -i a* out" | complete"#);
    let result: CompleteResult = test().cwd(root).run(code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert!(!result.stderr.contains('\u{1b}'), "{:?}", result.stderr);
    assert_contains(r"a\x1B[31m", &result.stderr);
    assert_contains("overriding mode 0444 (r--r--r--)?", &result.stderr);
    assert_eq!(fs::read_to_string(&dest)?, "old");
    Ok(())
}
