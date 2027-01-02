use nu_protocol::shell_error::ErrorSite;
use nu_test_support::prelude::*;
use rstest::rstest;

const RUNNER: &str = "let commands = $in; nu -n -c $commands | complete";

#[test]
#[deps(NU)]
fn moves_a_file(playground: Playground) -> Result {
    playground.empty_file("andres.txt")?;
    playground.dir("expected")?;

    let original = playground.path().join("andres.txt");
    let expected = playground.path().join("expected/yehuda.txt");

    let code = "mv andres.txt expected/yehuda.txt";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(!original.exists());
    assert!(expected.exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn overwrites_if_moving_to_existing_file_and_force_provided(playground: Playground) -> Result {
    playground.empty_file("andres.txt")?;
    playground.empty_file("jttxt")?;

    let original = playground.path().join("andres.txt");
    let expected = playground.path().join("jttxt");

    let code = "mv andres.txt -f jttxt";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(!original.exists());
    assert!(expected.exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn moves_a_directory(playground: Playground) -> Result {
    playground.dir("empty_dir")?;

    let original_dir = playground.path().join("empty_dir");
    let expected = playground.path().join("renamed_dir");

    let code = "mv empty_dir renamed_dir";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(!original_dir.exists());
    assert!(expected.exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn moving_directory_containing_cwd_errors(playground: Playground) -> Result {
    playground.dir("parent/child")?;

    let code = "cd parent/child; mv . ../../moved";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_contains("current working directory", result.stderr);
    assert!(playground.path().join("parent/child").is_dir());
    assert!(!playground.path().join("moved").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn moving_symlink_holding_cwd_errors(playground: Playground) -> Result {
    playground.dir("real")?;
    playground.symlink("real", "link")?;

    let code = "cd link; mv . ../moved";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_contains("current working directory", result.stderr);
    assert!(playground.path().join("link").is_symlink());
    Ok(())
}

#[test]
#[deps(NU)]
fn moves_the_file_inside_directory_if_path_to_move_is_existing_directory(
    playground: Playground,
) -> Result {
    playground.empty_file("jttxt")?;
    playground.dir("expected")?;

    let original_dir = playground.path().join("jttxt");
    let expected = playground.path().join("expected/jttxt");

    let code = "mv jttxt expected";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(!original_dir.exists());
    assert!(expected.exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn moves_the_directory_inside_directory_if_path_to_move_is_existing_directory(
    playground: Playground,
) -> Result {
    playground.empty_file("contributors/jttxt")?;
    playground.dir("expected")?;

    let original_dir = playground.path().join("contributors");
    let expected = playground.path().join("expected/contributors");

    let code = "mv contributors expected";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(!original_dir.exists());
    assert!(expected.exists());
    assert!(expected.join("jttxt").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn moves_using_path_with_wildcard(playground: Playground) -> Result {
    playground.at("originals", |originals| {
        originals.empty_file("andres.ini")?;
        originals.empty_file("caco3_plastics.csv")?;
        originals.empty_file("cargo_sample.toml")?;
        originals.empty_file("jt.ini")?;
        originals.empty_file("jt.xml")?;
        originals.empty_file("sgml_description.json")?;
        originals.empty_file("sample.ini")?;
        originals.empty_file("utf16.ini")?;
        originals.empty_file("yehuda.ini")?;
        Ok(())
    })?;
    playground.dir("work_dir")?;
    playground.dir("expected")?;

    let work_dir = playground.path().join("work_dir");
    let expected = playground.path().join("expected");

    let code = "mv ../originals/*.ini ../expected";
    let result: CompleteResult = test().cwd(work_dir).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    for file in ["yehuda.ini", "jt.ini", "sample.ini", "andres.ini"] {
        assert!(expected.join(file).exists());
    }
    Ok(())
}

#[test]
#[deps(NU)]
fn moves_using_a_glob(playground: Playground) -> Result {
    playground.at("meals", |meals| {
        meals.empty_file("arepa.txt")?;
        meals.empty_file("empanada.txt")?;
        meals.empty_file("taquiza.txt")?;
        Ok(())
    })?;
    playground.dir("work_dir")?;
    playground.dir("expected")?;

    let meal_dir = playground.path().join("meals");
    let work_dir = playground.path().join("work_dir");
    let expected = playground.path().join("expected");

    let code = "mv ../meals/* ../expected";
    let result: CompleteResult = test().cwd(work_dir).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(meal_dir.exists());
    for file in ["arepa.txt", "empanada.txt", "taquiza.txt"] {
        assert!(expected.join(file).exists());
    }
    Ok(())
}

#[test]
#[deps(NU)]
fn moves_a_directory_with_files(playground: Playground) -> Result {
    playground.at("vehicles/car", |car| {
        car.empty_file("car1.txt")?;
        car.empty_file("car2.txt")?;
        Ok(())
    })?;
    playground.at("vehicles/bicycle", |bicycle| {
        bicycle.empty_file("bicycle1.txt")?;
        bicycle.empty_file("bicycle2.txt")?;
        Ok(())
    })?;

    let original_dir = playground.path().join("vehicles");
    let expected_dir = playground.path().join("expected");

    let code = "mv vehicles expected";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(!original_dir.exists());
    assert!(expected_dir.exists());
    for file in [
        "car/car1.txt",
        "car/car2.txt",
        "bicycle/bicycle1.txt",
        "bicycle/bicycle2.txt",
    ] {
        assert!(expected_dir.join(file).exists());
    }
    Ok(())
}

#[test]
#[deps(NU)]
fn errors_if_source_doesnt_exist(playground: Playground) -> Result {
    playground.dir("test_folder")?;
    let code = "mv non-existing-file test_folder/";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0);
    assert_contains("not_found", result.stderr);
    Ok(())
}

#[test]
#[ignore = "GNU/uutils overwrites rather than error out"]
#[deps(NU)]
fn error_if_moving_to_existing_file_without_force(playground: Playground) -> Result {
    playground.empty_file("andres.txt")?;
    playground.empty_file("jttxt")?;

    let code = "mv andres.txt jttxt";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_contains("file already exists", result.stderr);
    Ok(())
}

#[test]
#[deps(NU)]
fn errors_if_destination_doesnt_exist(playground: Playground) -> Result {
    playground.empty_file("empty.txt")?;

    let code = "mv empty.txt does/not/exist/";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    let msg = result.stderr;

    assert_contains("failed to access", &msg);
    assert_contains("Not a directory", msg);
    Ok(())
}

#[test]
#[ignore = "GNU/uutils doesnt expand, rather cannot stat 'file?.txt'"]
#[deps(NU)]
fn errors_if_multiple_sources_but_destination_not_a_directory(playground: Playground) -> Result {
    playground.empty_file("file1.txt")?;
    playground.empty_file("file2.txt")?;
    playground.empty_file("file3.txt")?;

    let code = "mv file?.txt not_a_dir";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;

    assert_contains(
        "Can only move multiple sources if destination is a directory",
        result.stderr,
    );
    Ok(())
}

#[test]
#[deps(NU)]
fn errors_if_renaming_directory_to_an_existing_file(playground: Playground) -> Result {
    playground.dir("mydir")?;
    playground.empty_file("empty.txt")?;

    let code = "mv mydir empty.txt";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    let msg = result.stderr;
    assert_contains("cannot overwrite non-directory", &msg);
    assert_contains("with directory", msg);
    Ok(())
}

#[test]
#[deps(NU)]
fn errors_if_moving_to_itself(playground: Playground) -> Result {
    playground.dir("mydir/mydir_2")?;

    let code = "mv mydir mydir/mydir_2/";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0);
    let msg = result.stderr;

    assert_contains("cannot move", &msg);
    assert_contains("to a subdirectory", msg);

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run_with_data(RUNNER, "mv mydir mydir")?;
    assert_ne!(result.exit_code, 0);
    assert_contains("cannot move", &result.stderr);
    assert_contains("to a subdirectory", &result.stderr);
    Ok(())
}

#[test]
#[deps(NU)]
fn does_not_error_on_relative_parent_path(playground: Playground) -> Result {
    playground.empty_file("first/william_hartnell.txt")?;

    let original = playground.path().join("first/william_hartnell.txt");
    let expected = playground.path().join("william_hartnell.txt");

    let code = "mv william_hartnell.txt ./..";
    let result: CompleteResult = test()
        .cwd(playground.path().join("first"))
        .run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(!original.exists());
    assert!(expected.exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn move_files_using_glob_two_parents_up_using_multiple_dots(playground: Playground) -> Result {
    let files = &[
        "yehuda.yaml",
        "jtjson",
        "andres.xml",
        "kevin.txt",
        "many_more.ppl",
    ];

    playground.at("foo/bar", |bar| {
        for file in files {
            bar.empty_file(file)?;
        }
        Ok(())
    })?;

    let code = "mv * ...";
    let result: CompleteResult = test()
        .cwd(playground.path().join("foo/bar"))
        .run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    let original_dir = playground.path().join("foo/bar");
    let destination_dir = playground.path();

    assert!(files.iter().all(|file| destination_dir.join(file).exists()));
    assert!(!files.iter().all(|file| original_dir.join(file).exists()));
    Ok(())
}

#[test]
#[deps(NU)]
fn move_file_from_two_parents_up_using_multiple_dots_to_current_dir(
    playground: Playground,
) -> Result {
    playground.empty_file("hello_there")?;
    playground.dir("foo/bar")?;

    let code = "mv .../hello_there .";
    let result: CompleteResult = test()
        .cwd(playground.path().join("foo/bar"))
        .run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    let expected = playground.path().join("foo/bar/hello_there");
    let original = playground.path().join("hello_there");

    assert!(expected.exists());
    assert!(!original.exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn does_not_error_when_some_file_is_moving_into_itself(playground: Playground) -> Result {
    playground.dir("11")?;
    playground.dir("12")?;

    let original_dir = playground.path().join("11");
    let expected = playground.path().join("12/11");
    let code = "mv 1* 12";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(!original_dir.exists());
    assert!(expected.exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_takes_names_from_find(playground: Playground) -> Result {
    playground.empty_file("test.txt")?;

    let code = "ls | find test | mv $in.0.name success.txt; ls | $in.0.name";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_eq!(result.stdout.trim(), "success.txt");
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_directory_with_same_name(playground: Playground) -> Result {
    playground.dir("testdir")?;
    playground.dir("testdir/testdir")?;

    let cwd = playground.path().join("testdir");
    let code = "mv testdir ..";
    let result: CompleteResult = test().cwd(&cwd).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0);
    assert_contains("Not all files were moved", &result.stderr);

    assert!(cwd.join("testdir").exists());
    Ok(())
}

// Test that changing the case of a file/directory name works;
// this is an important edge case on Windows (and any other case-insensitive file systems).
// We were bitten badly by this once: https://github.com/nushell/nushell/issues/6583
#[test]
#[deps(NU)]
fn mv_change_case_of_directory(playground: Playground) -> Result {
    playground.empty_file("somedir/somefile.txt")?;

    let original_dir = String::from("somedir");
    let new_dir = String::from("SomeDir");

    let code = format!("mv {original_dir} {new_dir}");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    // Doing this instead of `Path::exists()` because we need to check file existence in
    // a case-sensitive way. `Path::exists()` is understandably case-insensitive on NTFS
    let files_in_test_directory: Vec<String> = std::fs::read_dir(playground.path())
        .unwrap()
        .map(|de| de.unwrap().file_name().to_string_lossy().into_owned())
        .collect();

    assert!(
        !files_in_test_directory.contains(&original_dir)
            && files_in_test_directory.contains(&new_dir)
    );

    assert!(
        playground
            .path()
            .join(new_dir)
            .join("somefile.txt")
            .exists()
    );
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_change_case_of_file(playground: Playground) -> Result {
    playground.empty_file("somefile.txt")?;

    let original_file_name = String::from("somefile.txt");
    let new_file_name = String::from("SomeFile.txt");

    let code = format!("mv {original_file_name} -f {new_file_name}");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    // Doing this instead of `Path::exists()` because we need to check file existence in
    // a case-sensitive way. `Path::exists()` is understandably case-insensitive on NTFS
    let files_in_test_directory: Vec<String> = std::fs::read_dir(playground.path())?
        .map(|de| de.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !files_in_test_directory.contains(&original_file_name)
            && files_in_test_directory.contains(&new_file_name)
    );
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_symlink_onto_its_target_keeps_target(playground: Playground) -> Result {
    playground.file("data.txt", "payload")?;
    playground.symlink("data.txt", "link.txt")?;

    let code = "mv link.txt data.txt";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0);

    let data = std::fs::read_to_string(playground.path().join("data.txt"))?;
    assert_eq!(data, "payload");
    Ok(())
}

#[test]
#[ignore = "Update not supported..remove later"]
#[deps(NU)]
fn mv_with_update_flag(playground: Playground) -> Result {
    playground.empty_file("valid.txt")?;
    playground.file("newer_valid.txt", "body")?;

    let code = "mv -uf valid.txt newer_valid.txt; open newer_valid.txt";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.stdout.trim(), "body");

    // create a file after assert to make sure that newest_valid.txt is newest
    std::thread::sleep(std::time::Duration::from_secs(1));
    playground.file("newest_valid.txt", "newest_body")?;
    let code = "mv -uf newest_valid.txt valid.txt; open valid.txt";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.stdout.trim(), "newest_body");

    // when destination doesn't exist
    playground.file("newest_valid.txt", "newest_body")?;
    let code = "mv -uf newest_valid.txt des_missing.txt; open des_missing.txt";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.stdout.trim(), "newest_body");
    Ok(())
}

#[test]
#[deps(NU)]
fn test_mv_no_clobber(playground: Playground) -> Result {
    let file_a = "test_mv_no_clobber_file_a";
    let file_b = "test_mv_no_clobber_file_b";
    playground.empty_file(file_a)?;
    playground.empty_file(file_b)?;

    let code = format!("mv -n {file_a} {file_b}");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    let code = "ls test_mv* | length";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.stdout.trim(), "2");
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_with_no_arguments(playground: Playground) -> Result {
    let code = "mv";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_contains("Missing file operand", result.stderr);
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_with_no_target(playground: Playground) -> Result {
    let code = "mv a";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_contains("Missing destination path", result.stderr);
    Ok(())
}

#[rstest]
#[case("a]c")]
#[case("a[c")]
#[case("a[bc]d")]
#[case("a][c")]
#[cfg_attr(windows, ignore)]
#[case("a]?c")]
#[cfg_attr(windows, ignore)]
#[case("a*.?c")]
#[nu_test_support::test]
#[deps(NU)]
fn mv_files_with_glob_metachars(
    #[ignore] playground: Playground,
    #[case] src_name: &str,
) -> Result {
    playground.file(src_name, "What is the sound of one hand clapping?")?;

    let src = playground.path().join(src_name);

    let code = format!("mv '{}' {}", src.display(), "hello_world_dest");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(playground.path().join("hello_world_dest").exists());
    Ok(())
}

#[rstest]
#[case("a]c")]
#[case("a[c")]
#[case("a[bc]d")]
#[case("a][c")]
#[cfg_attr(windows, ignore)]
#[case("a]?c")]
#[cfg_attr(windows, ignore)]
#[case("a*.?c")]
#[nu_test_support::test]
#[deps(NU)]
fn mv_files_with_glob_metachars_when_input_are_variables(
    #[ignore] playground: Playground,
    #[case] src_name: &str,
) -> Result {
    playground.file(src_name, "What is the sound of one hand clapping?")?;

    let src = playground.path().join(src_name);

    let code = format!("let f = '{}'; mv $f {}", src.display(), "hello_world_dest");
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(playground.path().join("hello_world_dest").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_with_cd(playground: Playground) -> Result {
    playground.file("tmp_dir/file.txt", "body")?;

    let code = "do { cd tmp_dir; let f = 'file.txt'; mv $f .. }; open file.txt";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.stdout.trim(), "body");
    Ok(())
}

#[test]
#[deps(NU)]
fn test_mv_inside_glob_metachars_dir(playground: Playground) -> Result {
    let sub_dir = "test[]";
    playground.file(format!("{sub_dir}/test_file.txt"), "hello")?;

    let code = "mv test_file.txt ../";
    let result: CompleteResult = test()
        .cwd(playground.path().join(sub_dir))
        .run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(
        !playground
            .path()
            .join(sub_dir)
            .join("test_file.txt")
            .exists()
    );
    assert!(playground.path().join("test_file.txt").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn test_mv_wildcards(playground: Playground) -> Result {
    let sub_dir = "test[]";
    playground.file(format!("{sub_dir}/.a"), "hello")?;

    let code = "mv * ../";
    let result: CompleteResult = test()
        .cwd(playground.path().join(sub_dir))
        .run_with_data(RUNNER, code)?;
    // by default, wildcard don't match dot files.
    assert_contains("File not found", result.stderr);
    assert!(playground.path().join(sub_dir).join(".a").exists());
    assert!(!playground.path().join(".a").exists());

    // unless `-a` flag is provided.
    let code = "mv -a * ../";
    let result: CompleteResult = test()
        .cwd(playground.path().join(sub_dir))
        .run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    // by default, wildcard don't match dot files.
    assert!(!playground.path().join(sub_dir).join(".a").exists());
    assert!(playground.path().join(".a").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_with_tilde(playground: Playground) -> Result {
    playground.at("~tilde", |tilde| {
        tilde.empty_file("f1.txt")?;
        tilde.empty_file("f2.txt")?;
        tilde.empty_file("f3.txt")?;
        Ok(())
    })?;
    playground.dir("~tilde2")?;

    // mv file
    let code = "mv '~tilde/f1.txt' ./";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert!(!playground.path().join("~tilde/f1.txt").exists());
    assert!(playground.path().join("f1.txt").exists());

    // pass variable
    let code = "let f = '~tilde/f2.txt'; mv $f ./";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert!(!playground.path().join("~tilde/f2.txt").exists());
    assert!(playground.path().join("f1.txt").exists());
    Ok(())
}

#[test]
#[deps(NU)]
#[cfg_attr(target_os = "macos", ignore)]
fn mv_verbose_message_mentions_source_and_destination(playground: Playground) -> Result {
    playground.empty_file("before.txt")?;

    let code = "mv -v before.txt after.txt | table -w 200";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert_contains("before.txt", &result.stdout);
    assert_contains("after.txt", &result.stdout);
    assert!(playground.path().join("after.txt").exists());
    assert!(!playground.path().join("before.txt").exists());
    Ok(())
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
#[deps(NU)]
fn mv_literal_directory(playground: Playground) -> Result {
    playground.empty_file("subdir/test.txt")?;
    playground.dir("dest")?;

    let code = "mv subdir dest";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(!playground.path().join("subdir").exists());
    assert!(playground.path().join("dest/subdir/test.txt").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_exact_replaces_empty_directory(playground: Playground) -> Result {
    playground.empty_file("foo/a.txt")?;
    playground.dir("bar")?;

    let code = "mv --exact foo bar";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);

    assert!(!playground.path().join("foo").exists());
    assert!(playground.path().join("bar/a.txt").exists());
    assert!(!playground.path().join("bar/foo").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_exact_errors_on_non_empty_directory(playground: Playground) -> Result {
    playground.empty_file("foo/a.txt")?;
    playground.empty_file("bar/b.txt")?;

    let code = "mv --exact foo bar";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0);

    assert!(playground.path().join("foo/a.txt").exists());
    assert!(playground.path().join("bar/b.txt").exists());
    assert!(!playground.path().join("bar/foo").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_exact_errors_moving_file_to_directory(playground: Playground) -> Result {
    playground.empty_file("a.txt")?;
    playground.dir("bar")?;

    let code = "mv --exact a.txt bar";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0);

    assert!(playground.path().join("a.txt").exists());
    assert!(!playground.path().join("bar/a.txt").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_exact_errors_with_multiple_sources(playground: Playground) -> Result {
    playground.empty_file("a.txt")?;
    playground.empty_file("b.txt")?;
    playground.dir("bar")?;

    let code = "mv --exact a.txt b.txt bar";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0);
    assert_contains("--exact takes one source", &result.stderr);
    assert_contains("2 sources given", &result.stderr);

    assert!(playground.path().join("a.txt").exists());
    assert!(playground.path().join("b.txt").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_exact_errors_with_glob_matching_multiple_sources(playground: Playground) -> Result {
    playground.empty_file("a.txt")?;
    playground.empty_file("b.txt")?;
    playground.dir("bar")?;

    let code = "mv --exact *.txt bar";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_ne!(result.exit_code, 0);
    assert_contains("--exact takes one source", &result.stderr);
    assert_contains("2 sources given", &result.stderr);

    assert!(playground.path().join("a.txt").exists());
    assert!(playground.path().join("b.txt").exists());
    assert!(!playground.path().join("bar/a.txt").exists());
    assert!(!playground.path().join("bar/b.txt").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_exact_verbose_reports_target_as_destination(playground: Playground) -> Result {
    playground.empty_file("foo/a.txt")?;
    playground.dir("bar")?;

    let code = "mv --exact -v foo bar | get 0.destination | path basename";
    let result: CompleteResult = test().cwd(playground.path()).run_with_data(RUNNER, code)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_eq!(result.stdout.trim(), "bar");

    assert!(!playground.path().join("foo").exists());
    assert!(playground.path().join("bar/a.txt").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn mv_into_read_only_directory_errors(playground: Playground) -> Result {
    use std::{fs, os::unix::fs::PermissionsExt};

    playground.empty_file("a.txt")?;
    playground.dir("bar")?;
    let bar = playground.path().join("bar");
    fs::set_permissions(&bar, fs::Permissions::from_mode(0o555))?;
    // root can write to read-only directories
    let is_root = fs::File::create(bar.join("probe")).is_ok();

    let result = test().cwd(playground.path()).run::<()>("mv a.txt bar");
    fs::set_permissions(&bar, fs::Permissions::from_mode(0o755))?;

    assert_eq!(result.is_ok(), is_root);
    assert_eq!(playground.path().join("a.txt").exists(), !is_root);
    Ok(())
}

#[test]
fn mv_into_directory_moves_the_rest_before_it_errors(playground: Playground) -> Result {
    playground.empty_file("a.txt")?;
    playground.empty_file("foo/x.txt")?;
    playground.empty_file("z.txt")?;
    playground.empty_file("bar/foo/y.txt")?;

    let err = test()
        .cwd(playground.path())
        .run("mv a.txt foo z.txt bar")
        .expect_error()?;
    assert_contains("Not all files were moved", err.to_string());

    assert!(playground.path().join("bar/a.txt").exists());
    assert!(playground.path().join("bar/z.txt").exists());
    assert!(playground.path().join("foo/x.txt").exists());
    Ok(())
}

#[test]
fn mv_update_into_directory_leaves_newer_files_without_error(playground: Playground) -> Result {
    let code = "
        mkdir bar
        'new' | save a.txt
        'old' | save bar/a.txt
        'old' | save b.txt
        'new' | save bar/b.txt
        touch -t 2020-01-01T00:00:00 bar/a.txt b.txt
        mv --update a.txt b.txt bar
    ";
    let () = test().cwd(playground.path()).run(code)?;

    // `a.txt` is newer than `bar/a.txt`, `b.txt` is older than `bar/b.txt`
    assert!(!playground.path().join("a.txt").exists());

    assert_eq!(
        std::fs::read_to_string(playground.path().join("bar/a.txt"))?,
        "new"
    );
    assert!(playground.path().join("b.txt").exists());
    Ok(())
}

#[test]
fn mv_errors_are_not_mixed_up_between_threads(playground: Playground) -> Result {
    // Every second move fails
    let code = "
        for i in 0..39 {
            mkdir $'src($i)/foo' $'dst($i)'
            touch $'src($i)/foo/x'
            if $i mod 2 == 0 { mkdir $'dst($i)/foo/y' }
        }
        0..39 | par-each --keep-order { |i|
            try { mv $'src($i)/foo' $'dst($i)'; false } catch { true }
        } | enumerate | all { |it| $it.item == ($it.index mod 2 == 0) }
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(true)
}

#[test]
fn mv_no_clobber_in_parallel_does_not_error(playground: Playground) -> Result {
    let code = "
        mkdir bar
        for i in 0..99 { mkdir $'src($i)'; touch $'src($i)/x' }
        0..99 | par-each { |i| mv --no-clobber $'src($i)/x' bar } | ignore
        ls bar | length
    ";

    test().cwd(playground.path()).run(code).expect_value_eq(1)
}

// On a case-insensitive file system, the glob matches the target with a different case.
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn mv_glob_that_matches_the_target_in_another_case(playground: Playground) -> Result {
    playground.dir("dir")?;
    playground.empty_file("a.txt")?;

    let () = test().cwd(playground.path()).run("mv * Dir")?;

    assert!(playground.path().join("dir/a.txt").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn mv_symlink_to_the_target_errors_when_not_moved(playground: Playground) -> Result {
    playground.dir("bar/link")?;
    playground.empty_file("bar/link/x")?;
    std::os::unix::fs::symlink("bar", playground.path().join("link"))?;

    let err = test()
        .cwd(playground.path())
        .run("mv link bar")
        .expect_error()?;
    assert_contains("Not all files were moved", err.to_string());
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_interactive_hard_link_into_directory(playground: Playground) -> Result {
    playground.dir("bar")?;
    let source = playground.path().join("a.txt");
    let dest = playground.path().join("bar/a.txt");
    std::fs::write(&source, "hello")?;
    std::fs::hard_link(&source, &dest)?;

    let declined: CompleteResult = test()
        .cwd(playground.path())
        .run(r#""n\n" | nu -n -c "mv -i -v a.txt bar | length" | complete"#)?;
    assert_eq!(declined.exit_code, 0, "stderr: {}", declined.stderr);
    assert_eq!(declined.stdout.trim(), "0", "stderr: {}", declined.stderr);
    assert!(source.exists());
    assert_eq!(std::fs::read_to_string(&dest)?, "hello");

    let accepted: CompleteResult = test()
        .cwd(playground.path())
        .run(r#""y\n" | nu -n -c "mv -i -v a.txt bar | length" | complete"#)?;
    #[cfg(windows)]
    {
        assert_eq!(accepted.exit_code, 0, "stderr: {}", accepted.stderr);
        assert_eq!(accepted.stdout.trim(), "1", "stderr: {}", accepted.stderr);
        assert!(!source.exists());
        assert_eq!(std::fs::read_to_string(&dest)?, "hello");
    }
    #[cfg(not(windows))]
    {
        assert_ne!(accepted.exit_code, 0, "stdout: {}", accepted.stdout);
        assert!(source.exists());
        assert_eq!(std::fs::read_to_string(&dest)?, "hello");
    }
    Ok(())
}

#[test]
#[deps(NU)]
fn mv_interactive_moves_only_confirmed_files(playground: Playground) -> Result {
    let root = playground.path();
    playground.dir("bar")?;
    for name in ["a", "b", "c"] {
        std::fs::write(root.join(name), "new")?;
    }
    std::fs::write(root.join("bar/a"), "old")?;
    std::fs::write(root.join("bar/b"), "old")?;

    let result: CompleteResult = test()
        .cwd(root)
        .run(r#""n\ny\n" | nu -n -c "mv -i -v a b c bar | length" | complete"#)?;
    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert_eq!(result.stdout.trim(), "2", "stderr: {}", result.stderr);
    assert!(root.join("a").exists() && !root.join("b").exists() && !root.join("c").exists());
    assert_eq!(std::fs::read_to_string(root.join("bar/a"))?, "old");
    assert_eq!(std::fs::read_to_string(root.join("bar/b"))?, "new");
    assert_eq!(std::fs::read_to_string(root.join("bar/c"))?, "new");
    Ok(())
}

#[test]
fn error_points_at_the_command(playground: Playground) -> Result {
    playground.dir("src_dir")?;
    playground.empty_file("dst_file")?;

    let mut tester = test().cwd(playground.path());
    let err = match tester.run("mv src_dir dst_file").expect_shell_error()? {
        ShellError::Generic(err) => err,
        other => panic!("expected a generic error, got: {other:?}"),
    };

    let ErrorSite::Span(span) = err.site else {
        panic!("expected a span in the command, got: {:?}", err.site);
    };
    assert_eq!(tester.engine_state.get_span_contents(span), b"mv");
    Ok(())
}
