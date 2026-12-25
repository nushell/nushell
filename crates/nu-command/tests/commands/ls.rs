use nu_test_support::prelude::*;
use pretty_assertions::assert_matches;
use rstest::rstest;

#[test]
fn lists_regular_files(playground: Playground) -> Result {
    playground.empty_file("andres.txt")?;
    playground.empty_file("jt.txt")?;
    playground.empty_file("yehuda.txt")?;

    test()
        .cwd(playground.path())
        .run("(ls).name")
        .expect_value_eq(["andres.txt", "jt.txt", "yehuda.txt"])
}

#[test]
fn lists_multiple_directory_arguments(playground: Playground) -> Result {
    playground.empty_file("one/a.txt")?;
    playground.empty_file("two/b.txt")?;

    test()
        .cwd(playground.path())
        .run("ls one two | get name | each { path basename } | sort | str join ','")
        .expect_value_eq("a.txt,b.txt")
}

#[test]
fn missing_glob_later_path_is_rejected_up_front(playground: Playground) -> Result {
    // `*.nope` matches nothing, so the glob is rejected along with the other patterns.
    playground.empty_file("one/a.txt")?;

    test()
        .cwd(playground.path())
        .run("ls one *.nope | first | get name | path basename")
        .expect_error_code_eq("nu::shell::error")
}

#[test]
fn missing_literal_later_path_is_rejected_up_front(playground: Playground) -> Result {
    playground.empty_file("one/a.txt")?;

    test()
        .cwd(playground.path())
        .run("ls one missing | first | get name | path basename")
        .expect_error_code_eq("nu::shell::io::not_found")
}

#[test]
fn missing_quoted_glob_later_path_keeps_literal_error(playground: Playground) -> Result {
    playground.empty_file("one/a.txt")?;

    let err = test()
        .cwd(playground.path())
        .run("ls one 'missing*' | first | get name | path basename")
        .expect_shell_error()?;
    let ShellError::Generic(err) = err else {
        panic!("expected a generic error, got {err:?}");
    };
    assert_eq!(err.error, "No matches found for 'missing*'");
    assert_eq!(err.msg, "File or folder not found");
    assert_eq!(
        err.help.as_deref(),
        Some(
            "Strings are not expanded as glob patterns. If you meant a glob, use \
                `into glob` or backticks, as in ls `missing*`"
        )
    );

    Ok(())
}

#[test]
fn missing_quoted_glob_variable_later_path_is_caught(playground: Playground) -> Result {
    playground.empty_file("one/a.txt")?;

    test()
        .cwd(playground.path())
        .run("let p = 'x[1].txt'; try { ls one $p | first | get name } catch { 'caught' }")
        .expect_value_eq("caught")
}

#[test]
#[cfg(unix)]
fn locked_literal_later_directory_is_rejected_up_front(playground: Playground) -> Result {
    use nu_protocol::shell_error::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;

    playground.empty_file("one/a.txt")?;
    playground.dir("locked")?;

    let is_root = nix::unistd::Uid::effective().is_root();
    let locked = playground.path().join("locked");
    let original_permissions = std::fs::metadata(&locked)?.permissions();

    let mut permissions = original_permissions.clone();
    permissions.set_mode(0o000);
    std::fs::set_permissions(&locked, permissions)?;
    let result: Result<Value> = test()
        .cwd(playground.path())
        .run("ls one locked | first | get name | path basename");
    std::fs::set_permissions(&locked, original_permissions)?;

    if !is_root {
        let err = result.expect_io_error()?;
        assert_matches!(
            err.kind,
            ErrorKind::Std(std::io::ErrorKind::PermissionDenied, ..)
        );
    }

    Ok(())
}

#[test]
fn literal_path_wrapped_in_ansi_link_is_listed(playground: Playground) -> Result {
    playground.empty_file("one/a.txt")?;
    playground.empty_file("two/b.txt")?;

    test()
        .cwd(playground.path())
        .run("ls one ('two' | ansi link) | get name | each { path basename } | sort | str join ','")
        .expect_value_eq("a.txt,b.txt")
}

fn assert_ls_prunes_directory_cycle(playground: Playground) -> Result {
    playground.empty_file("a/first.txt")?;
    playground.empty_file("z/last.txt")?;
    playground.symlink(".", "a/up")?;
    playground.symlink(".", "a/again")?;

    let mut tester = test().cwd(playground.path());
    tester
        .run("ls -a **/*.txt | first 3 | get name | each { path split | str join '/' } | sort")
        .expect_value_eq(["a/first.txt", "z/last.txt"])?;
    tester
        .run("ls */up/*/*.txt | get name | each { path split | str join '/' } | sort")
        .expect_value_eq(["a/up/a/first.txt", "a/up/z/last.txt"])?;
    tester
        .run("ls */up/**/*.txt | get name | each { path split | str join '/' } | sort")
        .expect_value_eq(["a/up/a/first.txt", "a/up/z/last.txt"])
}

#[test]
#[exp(nu_experimental::DC_GLOB = false)]
fn ls_prunes_directory_cycle(playground: Playground) -> Result {
    assert_ls_prunes_directory_cycle(playground)
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_dc_glob_prunes_directory_cycle(playground: Playground) -> Result {
    assert_ls_prunes_directory_cycle(playground)
}

fn assert_ls_resolves_explicit_symlink_in_bracket_cwd(playground: Playground) -> Result {
    playground.empty_file("work[1]/marker.txt")?;
    playground.symlink("work[1]", "work[1]/a/up")?;
    let mut tester = test().cwd(playground.path().join("work[1]"));

    tester
        .run("ls a/up/*.txt | get name | each { path split | str join '/' }")
        .expect_value_eq(["a/up/marker.txt"])?;
    tester
        .run("ls a/up/marker.txt | get name | each { path split | str join '/' }")
        .expect_value_eq(["a/up/marker.txt"])?;

    let mut tester = test().cwd(playground.path());
    tester
        .run("ls 'work[1]/a/up/marker.txt' | get name | each { path split | str join '/' }")
        .expect_value_eq(["work[1]/a/up/marker.txt"])?;
    let err = tester
        .run("ls 'work[1]/a/up/missing.txt'")
        .expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::Generic(err) if err.error == "No matches found for 'work[1]/a/up/missing.txt'"
    );
    Ok(())
}

#[test]
#[exp(nu_experimental::DC_GLOB = false)]
fn ls_resolves_explicit_symlink_in_bracket_cwd(playground: Playground) -> Result {
    assert_ls_resolves_explicit_symlink_in_bracket_cwd(playground)
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_dc_glob_resolves_explicit_symlink_in_bracket_cwd(playground: Playground) -> Result {
    assert_ls_resolves_explicit_symlink_in_bracket_cwd(playground)
}

#[cfg(windows)]
#[test]
fn lists_drive_relative_path_against_pwd(playground: Playground) -> Result {
    playground.empty_file("andres.txt")?;
    playground.dir("sub")?;
    playground.empty_file("sub/jt.txt")?;

    // e.g. `C:`, the drive `$env.PWD` is on
    let drive = playground.path().components().next().unwrap();
    let drive = drive.as_os_str().to_string_lossy();

    test()
        .cwd(playground.path())
        .run(format!("(ls {drive}).name"))
        .expect_value_eq(["andres.txt", "sub"])?;
    test()
        .cwd(playground.path())
        .run(format!("(ls {drive}sub).name"))
        .expect_value_eq([r"sub\jt.txt"])
}

#[test]
fn lists_regular_files_using_asterisk_wildcard(playground: Playground) -> Result {
    playground.empty_file("amigos.txt")?;
    playground.empty_file("arepas.clu")?;
    playground.empty_file("los.txt")?;
    playground.empty_file("tres.txt")?;

    test()
        .cwd(playground.path())
        .run("(ls *.txt).name")
        .expect_value_eq(["amigos.txt", "los.txt", "tres.txt"])
}

#[cfg(not(target_os = "windows"))]
#[test]
fn lists_regular_files_in_special_folder(playground: Playground) -> Result {
    playground.dir("[bbcd]")?;
    playground.empty_file("[abcd]/test.txt")?;
    playground.empty_file("abcd]/test.txt")?;
    playground.empty_file("abcd/*/test.txt")?;
    playground.empty_file("abcd/?/test.txt")?;
    playground.empty_file("abcd/?/test2.txt")?;

    test()
        .cwd(playground.path().join("abcd]"))
        .run("(ls).name")
        .expect_value_eq(["test.txt"])?;

    // Quote the path: `]` is a list closer and cannot appear unquoted inside
    // a parenthesized subexpression.
    test()
        .cwd(playground.path())
        .run(r#"(ls "abcd]").name"#)
        .expect_value_eq(["abcd]/test.txt"])?;

    test()
        .cwd(playground.path().join("[abcd]"))
        .run("(ls).name")
        .expect_value_eq(["test.txt"])?;

    test()
        .cwd(playground.path().join("[bbcd]"))
        .run("ls")
        .expect_value_eq([(); 0])?;

    test()
        .cwd(playground.path().join("abcd/*"))
        .run("(ls).name")
        .expect_value_eq(["test.txt"])?;

    test()
        .cwd(playground.path().join("abcd/?"))
        .run("(ls).name")
        .expect_value_eq(["test.txt", "test2.txt"])?;

    test()
        .cwd(playground.path().join("abcd/*"))
        .run("ls -D ../* | length")
        .expect_value_eq(2)?;

    test()
        .cwd(playground.path().join("abcd/*"))
        .run("ls ../* | length")
        .expect_value_eq(2)?;

    test()
        .cwd(playground.path().join("abcd/?"))
        .run("ls -D ../* | length")
        .expect_value_eq(2)?;

    test()
        .cwd(playground.path().join("abcd/?"))
        .run("ls ../* | length")
        .expect_value_eq(2)?;

    Ok(())
}

#[rstest::rstest]
#[case("j?.??.txt", 1)]
#[case("j????.txt", 2)]
#[case("?????.txt", 3)]
#[case("????c.txt", 1)]
#[case("ye??da.10.txt", 1)]
#[case("yehuda.?0.txt", 1)]
#[case("??????.10.txt", 2)]
#[case("[abcd]????.txt", 1)]
#[case("??[ac.]??.txt", 3)]
#[case("[ab]bcd/??.txt", 2)]
#[case("?bcd/[xy]y.txt", 2)]
#[case("?bcd/[xy]y.t?t", 2)]
#[case("[[]abcd[]].txt", 1)]
#[case("[[]?bcd[]].txt", 2)]
#[case("??bcd[]].txt", 2)]
#[case("??bcd].txt", 2)]
#[case("[[]?bcd].txt", 2)]
#[case("[[]abcd].txt", 1)]
#[case("[[][abcd]bcd[]].txt", 2)]
#[case("'[abcd].txt'", 1)]
#[case("'[bbcd].txt'", 1)]
fn lists_regular_files_using_question_mark(
    #[ignore] playground: Playground,
    #[case] ls_arg: &str,
    #[case] expected: i64,
) -> Result {
    playground.empty_file("abcd/xy.txt")?;
    playground.empty_file("bbcd/yy.txt")?;
    playground.empty_file("[abcd].txt")?;
    playground.empty_file("[bbcd].txt")?;
    playground.empty_file("yehuda.10.txt")?;
    playground.empty_file("jt.10.txt")?;
    playground.empty_file("jtabc.txt")?;
    playground.empty_file("abcde.txt")?;
    playground.empty_file("andres.10.txt")?;
    playground.empty_file("chicken_not_to_be_picked_up.100.txt")?;

    test()
        .cwd(playground.path())
        .run(format!("ls {ls_arg} | length"))
        .expect_value_eq(expected)
}

#[test]
fn lists_regular_files_using_question_mark_wildcard(playground: Playground) -> Result {
    playground.empty_file("yehuda.10.txt")?;
    playground.empty_file("jt.10.txt")?;
    playground.empty_file("andres.10.txt")?;
    playground.empty_file("chicken_not_to_be_picked_up.100.txt")?;

    test()
        .cwd(playground.path())
        .run("ls *.??.txt | length")
        .expect_value_eq(3)
}

#[test]
fn lists_all_files_in_directories_from_stream(playground: Playground) -> Result {
    playground.empty_file("root1.txt")?;
    playground.empty_file("root2.txt")?;
    playground.empty_file("dir_a/yehuda.10.txt")?;
    playground.empty_file("dir_a/jt10.txt")?;
    playground.empty_file("dir_b/andres.10.txt")?;
    playground.empty_file("dir_b/chicken_not_to_be_picked_up.100.txt")?;

    let code = "
            echo dir_a dir_b
            | each { |it| ls $it }
            | flatten
            | length
        ";
    test().cwd(playground.path()).run(code).expect_value_eq(4)
}

#[test]
fn does_not_fail_if_glob_matches_empty_directory(playground: Playground) -> Result {
    playground.dir("dir_a")?;

    test()
        .cwd(playground.path())
        .run("ls dir_a | length")
        .expect_value_eq(0)
}

#[test]
fn fails_when_glob_doesnt_match(playground: Playground) -> Result {
    playground.empty_file("root1.txt")?;
    playground.empty_file("root2.txt")?;

    let err = test()
        .cwd(playground.path())
        .run("ls root3*")
        .expect_shell_error()?;
    let ShellError::Generic(err) = err else {
        panic!("expected a generic error, got {err:?}");
    };
    assert_eq!(err.error, "No matches found for 'root3*'");
    assert_eq!(err.msg, "Pattern, file or folder not found");
    assert_eq!(err.help.as_deref(), Some("no matches found"));

    Ok(())
}

#[rstest]
#[case::plain("'*.rs'", "*.rs")]
#[case::space("'my dir/*.rs'", "my dir/*.rs")]
fn quoted_glob_pattern_explains_that_it_is_not_expanded(
    #[case] arg: &str,
    #[case] pattern: &str,
    #[ignore] playground: Playground,
) -> Result {
    // https://github.com/nushell/nushell/issues/16115

    playground.dir("my dir")?;
    playground.empty_file("foo.rs")?;
    playground.empty_file("my dir/x.rs")?;

    let err = test()
        .cwd(playground.path())
        .run(format!("ls {arg}"))
        .expect_shell_error()?;
    let ShellError::Generic(err) = err else {
        panic!("expected a generic error, got {err:?}");
    };
    assert_eq!(err.error, format!("No matches found for '{pattern}'"));
    assert_eq!(err.msg, "File or folder not found");
    assert_eq!(
        err.help.as_deref(),
        Some(&*format!(
            "Strings are not expanded as glob patterns. If you meant a glob, use \
                `into glob` or backticks, as in ls `{pattern}`"
        ))
    );

    Ok(())
}

#[test]
fn quoted_glob_pattern_with_backtick_only_suggests_into_glob(playground: Playground) -> Result {
    playground.empty_file("a`tick1")?;

    let err = test()
        .cwd(playground.path())
        .run("ls 'a`*'")
        .expect_shell_error()?;
    let ShellError::Generic(err) = err else {
        panic!("expected a generic error, got {err:?}");
    };
    assert_eq!(
        err.help.as_deref(),
        Some("Strings are not expanded as glob patterns. If you meant a glob, use `into glob`")
    );

    test()
        .cwd(playground.path())
        .run("ls ('a`*' | into glob) | get name.0")
        .expect_value_eq("a`tick1")
}

#[test]
fn quoted_invalid_glob_pattern_gets_the_plain_error(playground: Playground) -> Result {
    playground.empty_file("report1.txt")?;

    let err = test()
        .cwd(playground.path())
        .run("ls 'report[1.txt'")
        .expect_shell_error()?;
    let ShellError::Generic(err) = err else {
        panic!("expected a generic error, got {err:?}");
    };
    assert_eq!(err.msg, "Pattern, file or folder not found");
    assert_eq!(err.help.as_deref(), Some("no matches found"));

    Ok(())
}

#[test]
fn list_files_from_two_parents_up_using_multiple_dots(playground: Playground) -> Result {
    playground.empty_file("yahuda.yaml")?;
    playground.empty_file("jtjson")?;
    playground.empty_file("andres.xml")?;
    playground.empty_file("kevin.txt")?;

    playground.dir("foo")?;
    playground.dir("foo/bar")?;

    test()
        .cwd(playground.path().join("foo/bar"))
        .run("ls ... | length")
        .expect_value_eq(5)?;

    test()
        .cwd(playground.path().join("foo/bar"))
        .run(r#"ls ... | sort-by name | get name.0 | str replace -a '\' '/'"#)
        .expect_value_eq("../../andres.xml")
}

#[test]
fn let_typed_glob_expands_in_ls(playground: Playground) -> Result {
    playground.empty_file("a.toml")?;
    playground.empty_file("b.toml")?;
    playground.empty_file("c.txt")?;

    test()
        .cwd(playground.path())
        .run(r#"let g: glob = "*.toml"; ls $g | length"#)
        .expect_value_eq(2)
}

#[test]
fn let_into_glob_still_works_in_ls(playground: Playground) -> Result {
    playground.empty_file("a.toml")?;
    playground.empty_file("b.toml")?;
    playground.empty_file("c.txt")?;

    test()
        .cwd(playground.path())
        .run(r#"let g = "*.toml" | into glob; ls $g | length"#)
        .expect_value_eq(2)
}

#[test]
fn lists_hidden_file_when_explicitly_specified(playground: Playground) -> Result {
    playground.empty_file("los.txt")?;
    playground.empty_file("tres.txt")?;
    playground.empty_file("amigos.txt")?;
    playground.empty_file("arepas.clu")?;
    playground.empty_file(".testdotfile")?;

    test()
        .cwd(playground.path())
        .run("ls .testdotfile | length")
        .expect_value_eq(1)
}

#[test]
fn lists_all_hidden_files_when_glob_contains_dot(playground: Playground) -> Result {
    playground.empty_file("root1.txt")?;
    playground.empty_file("root2.txt")?;
    playground.empty_file(".dotfile1")?;
    playground.empty_file("dir_a/yehuda.10.txt")?;
    playground.empty_file("dir_a/jt10.txt")?;
    playground.empty_file("dir_a/.dotfile2")?;
    playground.empty_file("dir_b/andres.10.txt")?;
    playground.empty_file("dir_b/chicken_not_to_be_picked_up.100.txt")?;
    playground.empty_file("dir_b/.dotfile3")?;

    test()
        .cwd(playground.path())
        .run("ls **/.* | length")
        .expect_value_eq(3)
}

#[test]
// TODO Remove this cfg value when we have an OS-agnostic way
// of creating hidden files using the playground.
#[cfg(unix)]
fn lists_all_hidden_files_when_glob_does_not_contain_dot(playground: Playground) -> Result {
    playground.empty_file("root1.txt")?;
    playground.empty_file("root2.txt")?;
    playground.empty_file(".dotfile1")?;
    playground.empty_file("dir_a/yehuda.10.txt")?;
    playground.empty_file("dir_a/jt10.txt")?;
    playground.empty_file("dir_a/.dotfile2")?;
    playground.empty_file(".dir_b/andres.10.txt")?;
    playground.empty_file(".dir_b/chicken_not_to_be_picked_up.100.txt")?;
    playground.empty_file(".dir_b/.dotfile3")?;

    test()
        .cwd(playground.path())
        .run("ls **/* | length")
        .expect_value_eq(5)
}

#[test]
// TODO Remove this cfg value when we have an OS-agnostic way
// of creating hidden files using the playground.
#[cfg(unix)]
fn glob_with_hidden_directory(playground: Playground) -> Result {
    playground.empty_file(".dir_b/andres.10.txt")?;
    playground.empty_file(".dir_b/chicken_not_to_be_picked_up.100.txt")?;
    playground.empty_file(".dir_b/.dotfile3")?;

    let err = test()
        .cwd(playground.path())
        .run("ls **/* | length")
        .expect_shell_error()?;
    let err_msg = err.generic_msg()?;
    assert_contains("file or folder not found", err_msg);

    // will list files if provide `-a` flag.
    test()
        .cwd(playground.path())
        .run("ls -a **/* | length")
        .expect_value_eq(4)
}

#[test]
#[cfg(unix)]
fn fails_with_permission_denied(playground: Playground) -> Result {
    use nu_protocol::shell_error::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;

    playground.empty_file("dir_a/yehuda.11.txt")?;
    playground.empty_file("dir_a/jt10.txt")?;

    let is_root = nix::unistd::Uid::effective().is_root();
    let dir_a = playground.path().join("dir_a");
    let original_permissions = std::fs::metadata(&dir_a)?.permissions();

    let mut permissions = original_permissions.clone();
    permissions.set_mode(0o000);
    std::fs::set_permissions(&dir_a, permissions)?;
    let path_arg_result: Result<Value> = test().cwd(playground.path()).run("ls dir_a");

    let mut permissions = original_permissions.clone();
    permissions.set_mode(0o100);
    std::fs::set_permissions(&dir_a, permissions)?;
    let cwd_result: Result<Value> = test().cwd(&dir_a).run("ls");

    std::fs::set_permissions(&dir_a, original_permissions)?;

    if !is_root {
        let path_arg_err = path_arg_result.expect_io_error()?;
        let cwd_err = cwd_result.expect_io_error()?;

        assert_matches!(
            path_arg_err.kind,
            ErrorKind::Std(std::io::ErrorKind::PermissionDenied, ..)
        );
        assert_matches!(
            cwd_err.kind,
            ErrorKind::Std(std::io::ErrorKind::PermissionDenied, ..)
        );
    }

    Ok(())
}

#[test]
fn lists_files_including_starting_with_dot(playground: Playground) -> Result {
    playground.empty_file("yehuda.txt")?;
    playground.empty_file("jttxt")?;
    playground.empty_file("andres.txt")?;
    playground.empty_file(".hidden1.txt")?;
    playground.empty_file(".hidden2.txt")?;

    test()
        .cwd(playground.path())
        .run("ls -a | length")
        .expect_value_eq(5)
}

#[test]
fn list_all_columns(playground: Playground) -> Result {
    playground.empty_file("Leonardo.yaml")?;
    playground.empty_file("Raphael.json")?;
    playground.empty_file("Donatello.xml")?;
    playground.empty_file("Michelangelo.txt")?;

    // Normal Operation
    test()
        .cwd(playground.path())
        .run("ls | columns")
        .expect_value_eq(["name", "type", "size", "modified"])?;
    // Long
    let expected = cfg_select! {
        unix => [
            "name",
            "type",
            "target",
            "readonly",
            "mode",
            "num_links",
            "inode",
            "user",
            "group",
            "size",
            "created",
            "accessed",
            "modified",
        ],
        windows => [
            "name", "type", "target", "readonly", "size", "created", "accessed", "modified",
        ],
    };
    test()
        .cwd(playground.path())
        .run("ls -l | columns")
        .expect_value_eq(expected)
}

#[test]
fn lists_with_directory_flag(playground: Playground) -> Result {
    playground.empty_file("dir_files/nushell.json")?;
    playground.dir("dir_empty")?;

    let code = "
            ['.' '././.' '..' '../dir_files' '../dir_files/*']
            | each { |it| ls --directory ($it | into glob) }
            | flatten
            | get name
        ";
    let expected = [".", ".", "..", "../dir_files", "../dir_files/nushell.json"];
    #[cfg(windows)]
    let expected = expected.map(|e| e.replace('/', "\\"));

    test()
        .cwd(playground.path().join("dir_empty"))
        .run(code)
        .expect_value_eq(expected)
}

#[test]
fn lists_with_directory_flag_without_argument(playground: Playground) -> Result {
    playground.empty_file("dir_files/nushell.json")?;
    playground.dir("dir_empty")?;

    // Test if there are some files in the current directory
    test()
        .cwd(playground.path().join("dir_files"))
        .run("ls --directory | get name")
        .expect_value_eq(["."])?;

    // Test if there is no file in the current directory
    test()
        .cwd(playground.path().join("dir_empty"))
        .run("ls -D | get name")
        .expect_value_eq(["."])?;

    Ok(())
}

/// Rust's fs::metadata function is unable to read info for certain system files on Windows,
/// like the `C:\Windows\System32\Configuration` folder. https://github.com/rust-lang/rust/issues/96980
/// This test confirms that Nu can work around this successfully.
#[test]
#[cfg(windows)]
fn can_list_system_folder() -> Result {
    // the awkward `ls Configuration* | where name == "Configuration"` thing is for speed;
    // listing the entire System32 folder is slow and `ls Configuration*` alone
    // might return more than 1 file someday

    let code = r#"
        ls -l Configuration*
        | where name == "Configuration"
        | first -s 
        | select name type size modified accessed created
    "#;
    let out: nu_protocol::Record = test().cwd("C:\\Windows\\System32").run(code)?;

    assert_eq!(out["name"].as_str().unwrap(), "Configuration");
    assert_eq!(out["type"].as_str().unwrap(), "dir");

    let _ = out["size"].as_filesize()?;
    let _ = out["modified"].as_date()?;
    let _ = out["accessed"].as_date()?;
    let _ = out["created"].as_date()?;

    let _: Value = test()
        .cwd("C:\\Windows\\System32")
        .run("ls | where size > 10mb")?;

    Ok(())
}

#[test]
fn list_a_directory_not_exists(playground: Playground) -> Result {
    test()
        .cwd(playground.path())
        .run("ls a_directory_not_exists")
        .expect_error_code_eq("nu::shell::io::not_found")
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
#[test]
#[deps(NU)]
fn list_directory_contains_invalid_utf8(playground: Playground) -> Result {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let v: [u8; 4] = [7, 196, 144, 188];
    let s = OsStr::from_bytes(&v);

    let cwd = playground.path();
    let path = cwd.join(s);

    std::fs::create_dir_all(path).expect("failed to create directory");

    // Bare `ls` reads the directory directly (matching `ls .`) and lists the non-UTF-8 entry cleanly.
    let bare: Value = test().cwd(cwd).run("ls")?;
    let dot: Value = test().cwd(cwd).run("ls .")?;
    assert_eq!(bare, dot);
    test().cwd(cwd).run("ls | length").expect_value_eq(1)?;
    test()
        .cwd(cwd)
        .run("ls | get type.0")
        .expect_value_eq("dir")?;

    // Explicit glob `ls *` continues exercising `nu-glob`'s non-UTF-8 warning path.
    let result: CompleteResult = test().cwd(cwd).run("nu -n -c 'ls *' | complete")?;

    assert_contains("warning: get non-utf8 filename", result.stdout);
    assert_contains("No matches found for", result.stderr);

    Ok(())
}

#[test]
fn list_ignores_ansi(playground: Playground) -> Result {
    playground.empty_file("los.txt")?;
    playground.empty_file("tres.txt")?;
    playground.empty_file("amigos.txt")?;
    playground.empty_file("arepas.clu")?;

    // asserting no errors are raised
    let _: Value = test()
        .cwd(playground.path())
        .run("ls | find .txt | each {|| ls $in.name }")?;

    Ok(())
}

#[test]
fn list_unknown_long_flag() -> Result {
    let err = test().run("ls --full-path").expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::UnknownFlag(_, _, _, help) if help == "Did you mean: `--full-paths`?"
    );
    Ok(())
}

#[test]
fn list_unknown_short_flag() -> Result {
    let err = test().run("ls -r").expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::UnknownFlag(_, _, _, help) if help == "Use `--help` to see available flags"
    );
    Ok(())
}

#[test]
fn list_flag_false(playground: Playground) -> Result {
    // Check that ls flags respect explicit values

    playground.empty_file(".hidden")?;
    playground.empty_file("normal")?;
    playground.empty_file("another_normal")?;

    // TODO Remove this cfg value when we have an OS-agnostic way
    // of creating hidden files using the playground.
    #[cfg(unix)]
    {
        test()
            .cwd(playground.path())
            .run("ls --all=false | length")
            .expect_value_eq(2)?;
    }

    test()
        .cwd(playground.path())
        .run("ls --long=false | columns | length")
        .expect_value_eq(4)?;

    test()
        .cwd(playground.path())
        .run("ls --full-paths=false | get name | any { $in =~ / }")
        .expect_value_eq(false)?;

    Ok(())
}

#[test]
fn list_empty_string(playground: Playground) -> Result {
    playground.empty_file("yehuda.txt")?;

    test()
        .cwd(playground.path())
        .run("ls ''")
        .expect_error_code_eq("nu::shell::io::not_found")
}

#[test]
fn list_with_tilde(playground: Playground) -> Result {
    playground.empty_file("~tilde/f1.txt")?;
    playground.empty_file("~tilde/f2.txt")?;

    test()
        .cwd(playground.path())
        .run("(ls '~tilde').name")
        .expect_value_eq(cfg_select! {
            unix => ["~tilde/f1.txt", "~tilde/f2.txt"],
            windows => ["~tilde\\f1.txt", "~tilde\\f2.txt"],
        })?;

    test()
        .cwd(playground.path())
        .run("ls ~tilde")
        .expect_error_code_eq("nu::shell::io::not_found")?;

    // pass variable
    test()
        .cwd(playground.path())
        .run("let f = '~tilde'; (ls $f).name")
        .expect_value_eq(cfg_select! {
            unix => ["~tilde/f1.txt", "~tilde/f2.txt"],
            windows => ["~tilde\\f1.txt", "~tilde\\f2.txt"],
        })?;

    Ok(())
}

#[test]
fn list_with_multiple_path(playground: Playground) -> Result {
    playground.empty_file("f1.txt")?;
    playground.empty_file("f2.txt")?;
    playground.empty_file("f3.txt")?;

    test()
        .cwd(playground.path())
        .run("(ls f1.txt f2.txt).name")
        .expect_value_eq(["f1.txt", "f2.txt"])?;

    // report errors if one path not exists
    test()
        .cwd(playground.path())
        .run("ls asdf f1.txt")
        .expect_error_code_eq("nu::shell::io::not_found")?;

    // ls with spreading empty list should returns nothing.
    test()
        .cwd(playground.path())
        .run("ls ...[]")
        .expect_value_eq([(); 0])?;

    Ok(())
}

#[test]
fn list_inside_glob_metachars_dir(playground: Playground) -> Result {
    let sub_dir = "test[]";
    playground.empty_file("test[]/test_file.txt")?;

    test()
        .cwd(playground.path().join(sub_dir))
        .run("(ls test_file.txt).name.0 | path basename")
        .expect_value_eq("test_file.txt")
}

#[test]
fn list_inside_tilde_glob_metachars_dir(playground: Playground) -> Result {
    let sub_dir = "~test[]";
    playground.empty_file("~test[]/test_file.txt")?;

    // need name.0 | path basename because the output path
    // might be too long to output as a single line.
    test()
        .cwd(playground.path().join(sub_dir))
        .run("(ls test_file.txt).name.0 | path basename")
        .expect_value_eq("test_file.txt")?;

    test()
        .cwd(playground.path())
        .run("(ls '~test[]').name.0 | path basename")
        .expect_value_eq("test_file.txt")?;

    Ok(())
}

#[test]
fn list_symlink_with_full_path(playground: Playground) -> Result {
    playground.empty_file("test_file.txt")?;

    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink("test_file.txt", playground.path().join("test_link1"));
    #[cfg(windows)]
    let _ =
        std::os::windows::fs::symlink_file("test_file.txt", playground.path().join("test_link1"));

    test()
        .cwd(playground.path())
        .run("(ls -l test_link1).target.0")
        .expect_value_eq("test_file.txt")?;

    test()
        .cwd(playground.path())
        .run("(ls -lf test_link1).target.0")
        .expect_value_eq(playground.path().join("test_file.txt").to_string_lossy())?;

    Ok(())
}

#[test]
fn consistent_list_order(playground: Playground) -> Result {
    playground.empty_file("los.txt")?;
    playground.empty_file("tres.txt")?;
    playground.empty_file("amigos.txt")?;
    playground.empty_file("arepas.clu")?;

    let no_arg: Value = test().cwd(playground.path()).run("ls")?;
    let with_arg: Value = test().cwd(playground.path()).run("ls .")?;

    assert_eq!(no_arg, with_arg);

    Ok(())
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_dc_glob_literal_prefix_wildcard(playground: Playground) -> Result {
    playground.empty_file("subdir/nu_test1")?;
    playground.empty_file("subdir/nu_test2")?;
    playground.empty_file("subdir/other")?;

    // Unquoted glob patterns (bare words) parse as Expand
    test()
        .cwd(playground.path())
        .run("ls subdir/nu* | length")
        .expect_value_eq(2)
        .expect("ls subdir/nu* should list both nu_test files with dc-glob");

    Ok(())
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_dc_glob_literal_prefix_wildcard_metadata_populated(playground: Playground) -> Result {
    playground.empty_file("subdir/nu_test.txt")?;

    test()
        .cwd(playground.path())
        .run("ls subdir/nu* | get type.0")
        .expect_value_eq("file")
        .expect("ls subdir/nu* should populate type column with dc-glob");

    test()
        .cwd(playground.path())
        .run("ls subdir/nu* | get size.0 | into int")
        .expect_value_eq(0)
        .expect("ls subdir/nu* should populate size column with dc-glob");

    // modified column should be "datetime", not "nothing", when metadata is available
    test()
        .cwd(playground.path())
        .run("ls subdir/nu* | get modified.0 | describe")
        .expect_value_eq("datetime")
        .expect("ls subdir/nu* should populate modified column with dc-glob");

    Ok(())
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_dc_glob_wildcard_then_literal(playground: Playground) -> Result {
    playground.empty_file("subdir/nu_test1")?;
    playground.empty_file("subdir/nu_test2")?;
    playground.empty_file("subdir/other")?;

    test()
        .cwd(playground.path())
        .run("ls subdir/*nu* | length")
        .expect_value_eq(2)
        .expect("ls subdir/*nu* should list both nu_test files with dc-glob");

    Ok(())
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_dc_glob_wildcard_then_literal_metadata_populated(playground: Playground) -> Result {
    playground.empty_file("subdir/nu_test.txt")?;

    test()
        .cwd(playground.path())
        .run("ls subdir/*nu* | get type.0")
        .expect_value_eq("file")
        .expect("ls subdir/*nu* should populate type column with dc-glob");

    test()
        .cwd(playground.path())
        .run("ls subdir/*nu* | get size.0 | into int")
        .expect_value_eq(0)
        .expect("ls subdir/*nu* should populate size column with dc-glob");

    Ok(())
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_literal_directory(playground: Playground) -> Result {
    playground.empty_file("subdir/test.txt")?;

    test()
        .cwd(playground.path())
        .run("ls subdir | length")
        .expect_value_eq(1)
        .expect("ls literal directory should list its contents with dc-glob");

    Ok(())
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_literal_empty_directory(playground: Playground) -> Result {
    playground.dir("emptydir")?;

    // ls literal empty directory should not error with dc-glob
    test()
        .cwd(WORKSPACE_ROOT.as_path())
        .run_with_data("ls $in | length", playground.path().join("emptydir"))
        .expect_value_eq(0)
}

/// Regression for https://github.com/nushell/nushell/issues/18600#issuecomment-5077246342
///
/// `ls **` goes through `glob_from`, which rewrites the pattern to absolute
/// `{cwd}/**`. Multi-component trailing `**` must expand (directories only).
#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_dc_glob_bare_double_star(playground: Playground) -> Result {
    playground.empty_file("1/2/3/file.txt")?;
    playground.dir("foo/bar")?;

    // Nested directories present; file.txt must not appear (trailing ** is dir-only).
    // Must not error with "No matches found".
    // Compare expanded paths so relative vs absolute display names both work.
    let code = "
            let paths = (ls ** | get name | each { path expand } | sort)
            (
                ($paths | length) >= 5
                and ($paths | any {|p| $p | str ends-with $'(char psep)1'})
                and ($paths | any {|p| $p | str ends-with $'(char psep)1(char psep)2'})
                and ($paths | any {|p| $p | str ends-with $'(char psep)1(char psep)2(char psep)3'})
                and ($paths | any {|p| $p | str ends-with $'(char psep)foo'})
                and ($paths | any {|p| $p | str ends-with $'(char psep)foo(char psep)bar'})
                and not ($paths | any {|p| $p | str ends-with 'file.txt'})
            )
        ";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(true)
        .expect("ls ** should list nested dirs and not files with dc-glob");

    Ok(())
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_dc_glob_prefixed_trailing_double_star(playground: Playground) -> Result {
    playground.empty_file("foo/sibling.txt")?;
    playground.empty_file("foo/bar/nested.txt")?;

    // As with nu-glob: the directories below `foo`, not `foo` itself and no files.
    test()
        .cwd(playground.path())
        .run("ls foo/** | get name")
        .expect_value_eq([format!("foo{}bar", std::path::MAIN_SEPARATOR)])
        .expect("ls foo/** should list only the directories below foo with dc-glob");

    // `*` has to match a whole component, so `*/**` doesn't list `foo` itself either.
    test()
        .cwd(playground.path())
        .run("ls */** | get name")
        .expect_value_eq([format!("foo{}bar", std::path::MAIN_SEPARATOR)])
        .expect("ls */** should list only the directories below foo with dc-glob");

    Ok(())
}

/// With dc-glob, `{a,b}` alternates in a glob, and braces without a comma are literal.
#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_dc_glob_braces(playground: Playground) -> Result {
    playground.empty_file("a.rs")?;
    playground.empty_file("b.toml")?;
    playground.empty_file("c.txt")?;
    playground.empty_file("a{b}.txt")?;
    playground.empty_file("{x,y}")?;
    playground.dir("src")?;
    playground.empty_file("src/x.rs")?;
    playground.dir("tests")?;
    playground.empty_file("tests/y.rs")?;

    test()
        .cwd(playground.path())
        .run("ls *.{rs,toml} | get name | sort")
        .expect_value_eq(["a.rs", "b.toml"])?;

    // An argument can't start with `{`, which nushell reads as a record or closure.
    test()
        .cwd(playground.path())
        .run("ls ./{src,tests}/*.rs | get name | path basename | sort")
        .expect_value_eq(["x.rs", "y.rs"])?;

    test()
        .cwd(playground.path())
        .run("ls a{b}* | get name")
        .expect_value_eq(["a{b}.txt"])?;

    // A path that isn't a glob names itself, braces and all.
    test()
        .cwd(playground.path())
        .run("ls '{x,y}' | get name")
        .expect_value_eq(["{x,y}"])
}

// Windows does not allow `*` in filenames, so this regression only applies on Unix.
#[cfg(not(windows))]
#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_with_file_named_star_lists_all_entries(playground: Playground) -> Result {
    // Regression for #18631: with dc-glob, a file named `*` must not hide
    // every other entry when `ls` expands the default `*` pattern.
    // Use distinct names that stay unique on case-insensitive filesystems.

    playground.empty_file("file_a")?;
    playground.empty_file("file_b")?;
    playground.empty_file("file_c")?;
    playground.empty_file("*")?;
    playground.dir("dir_a")?;
    playground.dir("dir_b")?;
    playground.dir("dir_c")?;

    test()
        .cwd(playground.path())
        .run("ls | length")
        .expect_value_eq(7)?;

    test()
        .cwd(playground.path())
        .run("ls * | length")
        .expect_value_eq(7)?;

    Ok(())
}

#[test]
fn bare_ls_matches_ls_dot_across_flags_and_edge_cases(playground: Playground) -> Result {
    // Empty directory: both bare `ls` and `ls .` yield an empty list.
    playground.dir("empty_dir")?;
    let empty_bare: Value = test().cwd(playground.path().join("empty_dir")).run("ls")?;
    let empty_dot: Value = test()
        .cwd(playground.path().join("empty_dir"))
        .run("ls .")?;
    assert_eq!(empty_bare, empty_dot);
    test()
        .cwd(playground.path().join("empty_dir"))
        .run("ls | length")
        .expect_value_eq(0)?;

    // Regular directory with visible files, subdir, and dotfile.
    playground.empty_file("work/alpha.txt")?;
    playground.empty_file("work/beta.rs")?;
    playground.dir("work/sub")?;
    playground.empty_file("work/sub/nested.txt")?;
    playground.empty_file("work/.secret")?;

    let work = playground.path().join("work");
    for (bare_cmd, dot_cmd) in [
        ("ls", "ls ."),
        ("ls -a", "ls -a ."),
        ("ls -l", "ls -l ."),
        ("ls -s", "ls -s ."),
        ("ls -f", "ls -f ."),
        ("ls -D", "ls -D ."),
        ("ls -Ds", "ls -Ds ."),
        ("ls -t | sort-by name", "ls -t . | sort-by name"),
    ] {
        let bare: Value = test().cwd(&work).run(bare_cmd)?;
        let dot: Value = test().cwd(&work).run(dot_cmd)?;
        assert_eq!(bare, dot, "mismatch between `{bare_cmd}` and `{dot_cmd}`");
    }

    // `ls **` lists nested directories under default glob backend.
    let double_star: Vec<String> = test().cwd(&work).run("ls ** | get name")?;
    assert_eq!(double_star, vec!["sub"]);

    Ok(())
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_dc_glob_double_star_matches_default_backend(playground: Playground) -> Result {
    playground.empty_file("sub/nested.txt")?;

    let double_star: Vec<String> = test().cwd(playground.path()).run("ls ** | get name")?;
    assert_eq!(double_star, vec!["sub"]);

    Ok(())
}

#[cfg(unix)]
#[test]
fn hidden_only_dir_and_cd_hidden_dir_do_not_expose_dotfiles(playground: Playground) -> Result {
    // Hidden-only directory returns empty list without `-a`, and shows hidden file with `-a`.
    playground.empty_file("hidden_only/.only_hidden")?;
    let hidden_only = playground.path().join("hidden_only");

    test()
        .cwd(&hidden_only)
        .run("ls | length")
        .expect_value_eq(0)?;
    test()
        .cwd(&hidden_only)
        .run("ls . | length")
        .expect_value_eq(0)?;
    test()
        .cwd(&hidden_only)
        .run("ls -a | get name")
        .expect_value_eq([".only_hidden"])?;
    test()
        .cwd(&hidden_only)
        .run("ls -a . | get name")
        .expect_value_eq([".only_hidden"])?;

    // Inside `.hidden`, neither bare `ls` nor `ls .` should expose dotfiles without `-a`.
    playground.empty_file(".hidden/visible.txt")?;
    playground.empty_file(".hidden/.dotfile")?;
    let dot_dir = playground.path().join(".hidden");

    test()
        .cwd(&dot_dir)
        .run("ls | get name")
        .expect_value_eq(["visible.txt"])?;
    test()
        .cwd(&dot_dir)
        .run("ls . | get name")
        .expect_value_eq(["visible.txt"])?;
    test()
        .cwd(&dot_dir)
        .run("ls -a | get name")
        .expect_value_eq([".dotfile", "visible.txt"])?;

    Ok(())
}

#[test]
fn ls_symlink_size_matches_symlink_metadata(playground: Playground) -> Result {
    playground.file("target.txt", "hello world payload")?;
    playground.symlink("target.txt", "link_to_target")?;

    let expected_len = std::fs::symlink_metadata(playground.path().join("link_to_target"))?.len();
    let reported_size: i64 = test()
        .cwd(playground.path())
        .run("ls link_to_target | get size.0 | into int")?;

    assert_eq!(reported_size, expected_len as i64);
    Ok(())
}

#[test]
fn ls_metadata_exposes_no_internal_cache_keys(playground: Playground) -> Result {
    playground.empty_file("a.txt")?;

    let cols: Vec<String> = test()
        .cwd(playground.path())
        .run("ls | metadata | columns | sort")?;
    assert_eq!(
        cols,
        vec!["path_columns", "span", "table_width_priority_columns"]
    );

    let long_cols: Vec<String> = test()
        .cwd(playground.path())
        .run("ls -l | metadata | columns | sort")?;
    assert_eq!(long_cols, vec!["path_columns", "span"]);

    Ok(())
}

#[cfg(unix)]
fn assert_ls_ignore_permission_errors(playground: Playground) -> Result {
    use nu_protocol::shell_error::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;

    playground.empty_file("parent/sub-1/file")?;
    playground.empty_file("parent/.hidden/secret")?;
    playground.dir("parent/sub-2")?;

    let is_root = nix::unistd::Uid::effective().is_root();
    let locked = playground.path().join("parent/sub-2");
    let original_permissions = std::fs::metadata(&locked)?.permissions();

    let mut permissions = original_permissions.clone();
    permissions.set_mode(0o000);
    std::fs::set_permissions(&locked, permissions)?;

    let mut tester = test().cwd(playground.path());
    let without_flag: Result<Value> = tester.run("ls parent/**/*");
    let with_flag: Result<Value> = tester.run(
        "ls --ignore-permission-errors parent/**/* | get name | each { path split | str join '/' } | sort",
    );
    let with_threads: Result<Value> = tester.run(
        "ls --ignore-permission-errors --threads parent/**/* | get name | each { path split | str join '/' } | sort",
    );
    let with_all: Result<Value> = tester.run(
        "ls --ignore-permission-errors -a parent/**/* | get name | each { path split | str join '/' } | sort",
    );
    let direct_locked: Result<Value> = tester.run("ls --ignore-permission-errors parent/sub-2");

    std::fs::set_permissions(&locked, original_permissions)?;

    if !is_root {
        assert!(without_flag.is_err());

        let err = direct_locked.expect_io_error()?;
        assert_matches!(
            err.kind,
            ErrorKind::Std(std::io::ErrorKind::PermissionDenied, ..)
        );
    }

    with_flag.expect_value_eq(["parent/sub-1", "parent/sub-1/file", "parent/sub-2"])?;
    with_threads.expect_value_eq(["parent/sub-1", "parent/sub-1/file", "parent/sub-2"])?;
    with_all.expect_value_eq([
        "parent/.hidden",
        "parent/.hidden/secret",
        "parent/sub-1",
        "parent/sub-1/file",
        "parent/sub-2",
    ])?;

    Ok(())
}

#[cfg(unix)]
#[test]
#[exp(nu_experimental::DC_GLOB = false)]
fn ls_ignore_permission_errors(playground: Playground) -> Result {
    assert_ls_ignore_permission_errors(playground)
}

#[cfg(unix)]
#[test]
#[exp(nu_experimental::DC_GLOB)]
fn ls_dc_glob_ignore_permission_errors(playground: Playground) -> Result {
    assert_ls_ignore_permission_errors(playground)
}
