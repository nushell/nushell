use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
#[serial]
fn idx_init_sets_initialized_status(playground: Playground) -> Result {
    playground.empty_file("alpha.txt")?;

    test()
        .cwd(playground.path())
        .run("idx init . | get initialized")
        .expect_value_eq(true)
}

#[test]
#[serial]
fn idx_status_reports_initialized_after_init(playground: Playground) -> Result {
    playground.empty_file("beta.txt")?;

    test()
        .cwd(playground.path())
        .run("idx init .; idx status | get initialized")
        .expect_value_eq(true)
}

#[test]
#[serial]
fn idx_status_reports_watch_enabled_by_default(playground: Playground) -> Result {
    playground.empty_file("beta.txt")?;

    test()
        .cwd(playground.path())
        .run("idx init .; idx status | get watch")
        .expect_value_eq(true)
}

#[test]
#[serial]
fn idx_status_reports_scan_duration_as_duration(playground: Playground) -> Result {
    playground.empty_file("timed.txt")?;

    test()
        .cwd(playground.path())
        .run("idx init . --wait; idx status | get scan_duration | describe")
        .expect_value_eq("duration")
}

#[test]
#[serial]
fn idx_files_returns_records_with_full_path(playground: Playground) -> Result {
    playground.empty_file("gamma.txt")?;

    test()
        .cwd(playground.path())
        .run("idx init . --wait; idx files | get 0.full_path | str contains gamma.txt")
        .expect_value_eq(true)
}

#[test]
#[serial]
fn idx_files_returns_ext_and_native_types(playground: Playground) -> Result {
    playground.empty_file("quote.txt")?;

    test()
                .cwd(playground.path())
                .run("idx init . --wait; let row = (idx files quote | where file_name == quote.txt | first); let modified_kind = ($row.modified | describe | str downcase); ($row.ext == 'txt') and (($row.size | describe) == 'filesize') and ($modified_kind | str contains 'date')")
                .expect_value_eq(true)
}

#[test]
#[serial]
fn idx_init_wait_reports_scanning_as_false(playground: Playground) -> Result {
    playground.empty_file("scan-me.txt")?;

    test()
        .cwd(playground.path())
        .run("idx init . --wait | get scanning")
        .expect_value_eq(false)
}

#[test]
#[serial]
fn idx_init_wait_indexes_generated_files_before_returning(playground: Playground) -> Result {
    test()
                .cwd(playground.path())
                .run("let expected = 600; 0..($expected - 1) | each {|i| touch $\"bulk-($i).txt\" }; idx init . --wait; idx files | where {|row| $row.file_name | str starts-with 'bulk-' } | length")
                .expect_value_eq(600)
}

#[test]
#[serial]
fn idx_init_wait_status_reports_indexed_file_count(playground: Playground) -> Result {
    playground.empty_file("alpha.txt")?;
    playground.empty_file("beta.txt")?;
    playground.empty_file("gamma.txt")?;

    test()
            .cwd(playground.path())
            .run("let status = (idx init . --wait); let counted = (idx files | length); ($status | get files) == $counted")
            .expect_value_eq(true)
}

#[test]
#[serial]
fn idx_files_optional_query_uses_fuzzy_matching(playground: Playground) -> Result {
    playground.dir("src")?;
    playground.empty_file("src/main.rs")?;
    playground.empty_file("src/lib.rs")?;
    playground.empty_file("README.md")?;

    test()
        .cwd(playground.path())
        .run("idx init . --wait; idx files mai | where file_name == main.rs | length")
        .expect_value_eq(1)
}

#[test]
#[serial]
fn idx_dirs_returns_records_with_full_path(playground: Playground) -> Result {
    playground.dir("nested")?;
    playground.empty_file("nested/delta.txt")?;

    test()
            .cwd(playground.path())
            .run("idx init . --wait; idx dirs | get full_path | any {|path| $path | str contains 'nested' }")
            .expect_value_eq(true)
}

#[test]
#[serial]
fn idx_dirs_optional_query_filters_results(playground: Playground) -> Result {
    playground.dir("src/components")?;
    playground.dir("tests/fixtures")?;
    playground.empty_file("src/components/widget.nu")?;
    playground.empty_file("tests/fixtures/spec.nu")?;

    test()
        .cwd(playground.path())
        .run("idx init . --wait; idx dirs comp | get relative_path | any {|path| ($path | str contains 'src/components') or ($path | str contains 'src\\components') }")
        .expect_value_eq(true)
}

#[test]
#[serial]
fn idx_find_defaults_to_files_and_dirs(playground: Playground) -> Result {
    playground.dir("target-dir")?;
    playground.empty_file("target-file.txt")?;
    playground.empty_file("target-dir/inside.txt")?;

    test()
            .cwd(playground.path())
            .run("idx init . --wait; let rows = (idx find target); [($rows | where kind == file | length) ($rows | where kind == dir | length)] | to nuon")
            .expect_value_eq("[2, 1]")
}

#[test]
#[serial]
fn idx_limits_must_be_non_negative() -> Result {
    for command in ["idx find target --limit -1", "idx search target --limit -1"] {
        let err = test().run(command).expect_error()?;
        assert!(matches!(err, ShellError::NeedsPositiveValue { .. }));
    }
    Ok(())
}

#[test]
#[serial]
fn idx_live_views_exclude_tombstones(playground: Playground) -> Result {
    playground.dir("removed-tree")?;
    playground.empty_file("kept.txt")?;
    playground.empty_file("removed-tree/deleted.txt")?;

    let mut tester = test().cwd(playground.path());

    // Wait through fuzzy queries (the watcher applies removals asynchronously)
    let (): () = tester.run(
                r#"
                    idx init . --wait --no-content-indexing | ignore
                    rm --recursive removed-tree
                    mut attempts = 0
                    loop {
                        if (idx find deleted --files | is-empty) and (idx find removed-tree --dirs | is-empty) { break }
                        if $attempts >= 100 { error make { msg: "idx watcher did not process deletion" } }
                        $attempts += 1
                        sleep 20ms
                    }
                "#,
            )?;

    // Unfiltered views/status should only show live entries.
    tester
        .run(
            r#"
                        let files = idx files
                        let dirs = idx dirs
                        let status = idx status
                        [
                            (($files | where file_name == "deleted.txt") | is-empty)
                            (($dirs | where relative_path =~ "removed-tree") | is-empty)
                            ($status.files == ($files | length))
                            ($status.dirs == ($dirs | length))
                        ] | all {|value| $value }
                    "#,
        )
        .expect_value_eq(true)
}

#[test]
#[serial]
fn idx_watched_runtime_uses_one_live_picker(playground: Playground) -> Result {
    playground.empty_file("seed.txt")?;

    let mut tester = test().cwd(playground.path());

    let (): () = tester.run("idx init . --wait --no-content-indexing | ignore")?;

    // Once content search sees the watcher update, every live view should see the same file and dir.
    tester
            .run(
                r#"
                    let before = idx status
                    mkdir watched-dir
                    "watchprobe" | save watched-dir/watched.txt
                    mut attempts = 0
                    loop {
                        if not (idx search watchprobe | is-empty) { break }
                        if $attempts >= 100 { error make { msg: "idx watcher did not process creation" } }
                        $attempts += 1
                        sleep 20ms
                    }
                    
                    let status = idx status
                    [
                        (idx files watched | length)
                        (idx dirs watched | length)
                        (idx find watched --files | length)
                        (idx find watched --dirs | length)
                        ($status.files - $before.files)
                        ($status.dirs - $before.dirs)
                    ] | all {|count| $count > 0 }
                "#,
            )
            .expect_value_eq(true)
}

#[test]
#[serial]
fn idx_search_finds_content(playground: Playground) -> Result {
    playground.file("searchable.txt", "hello from idx search")?;
    playground.file("other.txt", "unrelated")?;

    test()
            .cwd(playground.path())
            .run("idx init . --wait; idx search hello | get 0.relative_path | str contains searchable.txt")
            .expect_value_eq(true)
}

#[test]
#[serial]
fn idx_search_limit_is_not_capped_per_file(playground: Playground) -> Result {
    test()
            .cwd(playground.path())
            .run("1..250 | each {|i| $'line ($i) match' } | str join (char nl) | save many.txt; idx init . --wait | ignore; idx search match --limit 1000 | length")
            .expect_value_eq(250)
}

#[test]
#[serial]
fn idx_search_limit_is_exact(playground: Playground) -> Result {
    test()
            .cwd(playground.path())
            .run("1..250 | each {|i| $'line ($i) match' } | str join (char nl) | save many.txt; idx init . --wait | ignore; idx search match --limit 10 | length")
            .expect_value_eq(10)
}

#[test]
#[serial]
fn idx_search_uses_relative_path_from_current_directory(playground: Playground) -> Result {
    playground.dir("src")?;
    playground.file("src/main.rs", "pattern found here")?;

    test()
        .cwd(playground.path())
        .run("cd src; idx init .. --wait; idx search pattern | get 0.relative_path")
        .expect_value_eq("main.rs")
}

#[test]
#[serial]
fn idx_find_uses_relative_path_from_current_directory(playground: Playground) -> Result {
    playground.dir("src")?;
    playground.empty_file("src/main.rs")?;

    test()
        .cwd(playground.path())
        .run("cd src; idx init .. --wait; idx find main | where kind == file | get 0.relative_path")
        .expect_value_eq("main.rs")
}

#[test]
#[serial]
fn idx_search_bracket_pattern_finds_content(playground: Playground) -> Result {
    playground.file("test.txt", "Lyrics[")?;
    playground.file("other.txt", "unrelated")?;

    test()
        .cwd(playground.path())
        .run("idx init . --wait; idx search 'Lyrics[' | length")
        .expect_value_eq(1)
}

#[test]
#[serial]
fn idx_search_question_mark_as_literal_text(playground: Playground) -> Result {
    playground.file("code.rs", "foo? bar")?;
    playground.file("other.rs", "just foo")?;

    test()
        .cwd(playground.path())
        .run("idx init . --wait; idx search 'foo?' | length")
        .expect_value_eq(1)
}

#[test]
#[serial]
fn idx_search_bracket_literal_example_finds_content(playground: Playground) -> Result {
    playground.file("example.rs", "arr[0] = value")?;
    playground.file("other.txt", "unrelated")?;

    test()
        .cwd(playground.path())
        .run("idx init . --wait; idx search 'arr[0]' | length")
        .expect_value_eq(1)
}

#[test]
#[serial]
fn idx_search_glob_with_path_separator_example_filters_files(playground: Playground) -> Result {
    playground.file("tests/search_test.rs", "pattern found here")?;
    playground.file("src/main.rs", "pattern found here")?;

    test()
        .cwd(playground.path())
        .run("idx init . --wait; idx search pattern tests/* | length")
        .expect_value_eq(1)
}

#[test]
#[serial]
fn idx_search_brace_glob_still_filters_files(playground: Playground) -> Result {
    playground.file("alpha.rs", "pattern found here")?;
    playground.file("beta.js", "pattern found here")?;

    test()
        .cwd(playground.path())
        .run("idx init . --wait; idx search pattern *.{rs,js} | length")
        .expect_value_eq(2)
}

#[test]
#[serial]
fn idx_drop_clears_runtime(playground: Playground) -> Result {
    playground.empty_file("alpha.txt")?;

    test()
        .cwd(playground.path())
        .run("idx init . --wait; idx drop | get dropped")
        .expect_value_eq(true)?;

    test()
        .cwd(playground.path())
        .run("idx status | get initialized")
        .expect_value_eq(false)
}

#[test]
#[serial]
fn idx_load_restores_a_saved_index_without_scanning(playground: Playground) -> Result {
    playground.file("project/notes.txt", "needle in the notes")?;
    playground.empty_file("project/src/main.rs")?;

    let mut tester = test().cwd(playground.path());
    tester
        .run("idx init project --wait --no-watch | ignore; idx save project.fff | get files")
        .expect_value_eq(2)?;

    // A file created after the save stays out of the loaded index, which shows `idx load` did not scan.
    playground.empty_file("project/created_after_save.txt")?;
    let code = "
        idx drop | ignore
        let status = idx load project.fff project
        [
            $status.watch
            $status.files
            (idx files | get file_name | sort)
            (idx search needle | get 0.relative_path | path basename)
        ]
    ";
    tester.run(code).expect_value_eq(test_value!([
        false,
        2,
        ["main.rs", "notes.txt"],
        "notes.txt"
    ]))
}

// Content indexing is the default, and it is the case where the rescan waits for indexing to finish first.
#[rstest]
#[case::content_indexing(false)]
#[case::no_content_indexing(true)]
#[nu_test_support::test]
#[serial]
fn idx_save_includes_files_the_watcher_added(
    #[case] no_content_indexing: bool,
    #[ignore] playground: Playground,
) -> Result {
    playground.empty_file("project/seed.txt")?;

    let code = r#"
        let no_content_indexing = $in
        idx init project --wait --no-content-indexing=$no_content_indexing | ignore
        touch project/added.txt
        mut attempts = 0
        loop {
            if not (idx files added | where file_name == added.txt | is-empty) { break }
            if $attempts >= 100 { error make { msg: "idx watcher did not process creation" } }
            $attempts += 1
            sleep 20ms
        }
        idx save project.fff | ignore
        idx drop | ignore
        idx load project.fff project | ignore
        idx files | get file_name | sort
    "#;
    test()
        .cwd(playground.path())
        .run_with_data(code, no_content_indexing)
        .expect_value_eq(["added.txt", "seed.txt"])
}

// The watcher indexes a new directory with its first file, and the directory stays listed after that file moves away.
#[test]
#[serial]
fn idx_save_includes_a_directory_whose_new_files_moved_away(playground: Playground) -> Result {
    playground.empty_file("project/seed.txt")?;

    let code = r#"
        def wait-for-file [present: bool] {
            mut attempts = 0
            loop {
                if (idx files moved | where file_name == moved.txt | is-not-empty) == $present { break }
                if $attempts >= 100 { error make { msg: "idx watcher did not process the change" } }
                $attempts += 1
                sleep 20ms
            }
        }
        idx init project --wait | ignore
        mkdir project/later
        touch project/later/moved.txt
        wait-for-file true
        mv project/later/moved.txt moved.txt
        wait-for-file false
        let live = idx dirs | get relative_path | sort
        idx save project.fff | ignore
        idx drop | ignore
        idx load project.fff project | ignore
        let loaded = idx dirs | get relative_path | sort
        [($live | any {|dir| $dir starts-with later }) ($loaded == $live)]
    "#;
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq([true, true])
}

#[test]
#[serial]
fn idx_save_requires_an_index(playground: Playground) -> Result {
    let err = test()
        .cwd(playground.path())
        .run("idx drop | ignore; idx save project.fff")
        .expect_shell_error()?;
    assert_contains("idx is not initialized", err.generic_error()?);
    Ok(())
}

#[test]
#[serial]
fn idx_load_keeps_the_current_index_when_the_file_is_not_an_index(
    playground: Playground,
) -> Result {
    playground.file("not-an-index.fff", "plain text")?;
    playground.empty_file("project/kept.txt")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("idx init project --wait --no-watch | ignore")?;
    let err = tester
        .run("idx load not-an-index.fff project")
        .expect_shell_error()?;
    assert_contains("invalid or obsolete", err.generic_msg()?);
    tester
        .run("idx files | get file_name")
        .expect_value_eq(["kept.txt"])
}

#[test]
#[serial]
fn idx_watch_explains_that_a_loaded_index_does_not_watch(playground: Playground) -> Result {
    playground.empty_file("project/seed.txt")?;

    let code = "
        idx init project --wait --no-watch | ignore
        idx save project.fff | ignore
        idx load project.fff project | ignore
        idx watch
    ";
    let err = test()
        .cwd(playground.path())
        .run(code)
        .expect_shell_error()?;
    assert_contains("idx load", err.generic_msg()?);
    Ok(())
}

#[cfg(unix)]
#[test]
#[serial]
fn idx_load_refuses_a_path_that_is_not_a_regular_file(playground: Playground) -> Result {
    playground.dir("project")?;

    let err = test()
        .cwd(playground.path())
        .run("idx load /dev/null project")
        .expect_shell_error()?;
    assert_contains("regular file", err.generic_error()?);
    Ok(())
}
