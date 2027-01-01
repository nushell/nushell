use nu_test_support::prelude::*;
#[cfg(unix)]
use rstest::rstest;
use std::path::Path;

/// Runs a `nu` snippet with ANSI coloring enabled, fixed datetime formatting (to avoid
/// relative-time rollovers between back-to-back runs), and configurable OSC 8 clickable links.
fn run_table_ansi(cwd: &Path, osc8: bool, pipeline: &str) -> Result<String> {
    let code = format!(
        "
            $env.config.use_ansi_coloring = true
            $env.config.ls.use_ls_colors = true
            $env.config.ls.clickable_links = true
            $env.config.shell_integration.osc8 = {osc8}
            $env.config.datetime_format.table = '%Y-%m-%d %H:%M:%S'
            $env.config.datetime_format.normal = '%Y-%m-%d %H:%M:%S'
            {pipeline}
        "
    );
    test().cwd(cwd).run(&code)
}

#[cfg(unix)]
#[rstest]
#[case::rows("ls | table")]
#[case::record("ls | first | table")]
#[case::list("ls | get name | table")]
#[case::scalar("ls | get name.0 | table")]
#[case::trim("ls | get name | str trim | table")]
#[case::rename("ls | rename file | table")]
#[case::nested("ls | group-by type | table --expand --width 180")]
#[case::group("ls | group-by type | get file | where name starts-with a | get name | table")]
#[case::items(
    "ls | group-by type --to-table | get items.0 | where name starts-with a | get name | table"
)]
#[case::stream("ls | wrap files | get files | table")]
#[case::metadata("ls | metadata set { |m| $m } | table")]
#[case::collect("ls -l | get name | collect | table")]
#[case::grid("ls | grid")]
#[case::grid_column("ls | grid name")]
#[case::grid_nested("ls | group-by type --to-table | grid items --width 240")]
#[case::grid_list("ls | get name | grid")]
fn ls_escapes_filenames_with_colors_disabled(
    #[case] pipeline: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.empty_file("a\tb\nc.txt")?;
    let shown: String = test().cwd(playground.path()).run(format!(
        "$env.config.use_ansi_coloring = false; $env.config.ls.use_ls_colors = false; {pipeline}"
    ))?;
    assert!(shown.contains(r"a\u{9}b\u{a}c.txt"), "{shown:?}");
    Ok(())
}

#[cfg(unix)]
#[rstest]
#[case::cached("ls -s sub | table --icons", 1)]
#[case::renamed("ls sub | rename file | metadata set --path-columns [file] | table", 1)]
#[case::both(
    "ls sub | select name NAME! | metadata set --path-columns [name NAME] | table",
    2
)]
fn ls_decorates_the_actual_path_and_escapes_only_the_label(
    #[case] pipeline: &str,
    #[case] copies: usize,
    #[ignore] playground: Playground,
) -> Result {
    playground.empty_file("sub/tab\tname.rs")?;
    playground.empty_file(r"sub/tab\u{9}name.rs")?;
    let listing = run_table_ansi(playground.path(), true, pipeline)?;
    assert_eq!(
        listing.matches("/sub/tab%09name.rs").count(),
        copies,
        "{listing:?}"
    );
    assert_eq!(
        listing.matches("/sub/tab%5Cu%7B9%7Dname.rs").count(),
        copies,
        "{listing:?}"
    );
    assert_eq!(listing.matches(r"tab\u{9}name.rs").count(), 2 * copies);
    Ok(())
}

#[cfg(unix)]
#[test]
fn ls_highlights_the_label_and_links_the_original_path(playground: Playground) -> Result {
    playground.empty_file("sub/tab\tname.rs")?;
    let shown = run_table_ansi(
        playground.path(),
        true,
        "ls -s sub | find tab | sort-by name | first | table",
    )?;
    assert!(shown.contains("/sub/tab%09name.rs"), "{shown:?}");
    assert!(shown.contains(r"\u{9}name.rs"), "{shown:?}");
    assert!(!shown.contains('\t'), "{shown:?}");
    Ok(())
}

#[cfg(unix)]
#[test]
fn ls_grid_escapes_both_labels(playground: Playground) -> Result {
    playground.empty_file("sub/tab\tname.rs")?;
    playground.empty_file(r"sub/tab\u{9}name.rs")?;
    let grid = run_table_ansi(playground.path(), false, "ls sub | grid -ci name")?;
    assert_eq!(grid.matches(r"tab\u{9}name.rs").count(), 2, "{grid:?}");
    assert!(!grid.contains('\t'), "{grid:?}");
    Ok(())
}

#[cfg(unix)]
#[rstest]
#[case::indexed("table")]
#[case::no_index("table -i false")]
#[case::expanded("table -e")]
#[case::collapsed("table -c")]
fn ls_lookalike_headers_keep_separate_columns(
    #[case] viewer: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.empty_file("a\tb")?;
    let shown: String = test().cwd(playground.path()).run(format!(
        r#"$env.config.use_ansi_coloring = false
        $env.config.table.missing_value_symbol = 'missing'
        ls | select name | rename "a\tb" | append {{'a\u{{9}}b': literal}} | {viewer}"#
    ))?;
    // Both headers and the first value share a label. Collapsed tables show
    // heterogeneous records vertically, the other modes show two sparse columns.
    assert_eq!(shown.matches(r"a\u{9}b").count(), 3, "{shown:?}");
    assert!(shown.contains("literal"), "{shown:?}");
    if viewer != "table -c" {
        assert_eq!(shown.matches("missing").count(), 2, "{shown:?}");
    }
    Ok(())
}

#[cfg(unix)]
#[rstest]
#[case::grid(r#"ls | select type | rename "a\tb" | grid"#, 1)]
#[case::paged(
    r#"$env.config.table.stream_page_size = 1
       ls | select type | rename "a\tb" | prepend {'a\u{9}b': literal} | table"#,
    2
)]
fn ls_renders_keys_when_the_name_arrives(
    #[case] pipeline: &str,
    #[case] labels: usize,
    #[ignore] playground: Playground,
) -> Result {
    playground.empty_file("a\tb")?;
    let shown: String = test().cwd(playground.path()).run(pipeline)?;
    assert_eq!(shown.matches(r"a\u{9}b").count(), labels, "{shown:?}");
    assert!(!shown.contains('\t'), "{shown:?}");
    Ok(())
}

#[cfg(unix)]
#[rstest]
#[case::rows("table")]
#[case::record("first | table")]
#[case::theme_source(r#"metadata set { merge {source: "into html --list"} } | table"#)]
fn ls_renamed_header_keeps_path_and_search_metadata(
    #[case] viewer: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.empty_file("a\tb")?;
    let pipeline = r#"ls | select name | rename "a\tb"
        | metadata set --path-columns ["a\tb"]
        | metadata set { merge {search_highlight: {regex: a columns: ["a\tb"]}} }"#;
    let shown = run_table_ansi(playground.path(), true, &format!("{pipeline} | {viewer}"))?;
    assert!(shown.contains("/a%09b"), "{shown:?}");
    assert!(shown.contains("\x1b[41;39ma"), "{shown:?}");
    assert!(shown.contains(r"a\u{9}b"), "{shown:?}");
    assert!(!shown.contains('\t'), "{shown:?}");
    Ok(())
}

#[cfg(unix)]
#[rstest]
#[case::general("table")]
#[case::expanded("table -e")]
fn ls_renamed_header_keeps_width_priority(
    #[case] viewer: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.empty_file("a\tb")?;
    let pipeline = r#"ls | select name | rename "a\tb" | update "a\tb" priority_value_12345
        | insert b value_1111111111111111 | insert c value_2222222222222222
        | insert d value_3333333333333333 | metadata set --table-width-priority-columns"#;
    let render = |key| -> Result<String> {
        test()
            .cwd(playground.path())
            .run(format!("{pipeline} [{key}] | {viewer} -w 65"))
    };
    assert!(render(r#""a\tb""#)?.contains("priority_value_12345"));
    assert!(!render(r"'a\u{9}b'")?.contains("priority_value_12345"));
    Ok(())
}

#[cfg(unix)]
#[rstest]
#[case::rows("ls | group-by name | table -e -w 180")]
#[case::names("ls | get name | group-by | table -e -w 180")]
#[case::nested("ls | group-by type name | table -e -w 220")]
#[case::collapsed("ls | group-by type name | table -c -w 220")]
fn ls_group_keys_remain_distinct_when_escaped(
    #[case] pipeline: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.empty_file("a\tb")?;
    playground.empty_file(r"a\u{9}b")?;
    playground.empty_file(r"other\name")?;
    let groups = run_table_ansi(playground.path(), false, pipeline)?;
    assert!(!groups.contains('\t'), "{groups:?}");
    // The raw keys and values stay separate even though their labels coincide.
    assert_eq!(groups.matches(r"a\u{9}b").count(), 4, "{groups:?}");
    assert_eq!(groups.matches(r"other\name").count(), 2, "{groups:?}");
    Ok(())
}

#[cfg(unix)]
#[rstest]
#[case::updated(r#"ls | update name "x\ty" | get name.0 | table"#, "x\ty")]
#[case::note(r#"ls | insert note "x\ty" | get note.0 | table"#, "x\ty")]
#[case::grid(r#"ls | insert NAME "x\ty" | grid NAME"#, "x\ty\n")]
#[case::appended(r#"ls | get name | append "x\ty" | grid"#, "a\\u{9}b │ x\ty\n")]
#[case::modified(
    r#"ls | get name | str replace a "prefix a" | first | table"#,
    "prefix a\tb"
)]
#[case::copy(
    r#"ls | get name | append "a\tb" | str trim | grid"#,
    "a\\u{9}b │ a\\u{9}b\n"
)]
#[case::same_note(r#"ls | insert note "a\tb" | get note.0 | table"#, r"a\u{9}b")]
#[case::each(r#"ls | each { "a\tb" } | first | table"#, "a\tb")]
#[case::par_each(r#"ls | par-each { "a\tb" } | first | table"#, "a\tb")]
#[case::assignment("let name = (ls | get name.0); $name | table", "a\tb")]
#[case::removed(
    "ls | metadata set { reject escape_filenames } | get name.0 | table",
    "a\tb"
)]
fn filename_display_matches_whole_names_while_marked(
    #[case] pipeline: &str,
    #[case] expected: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.empty_file("a\tb")?;
    test()
        .cwd(playground.path())
        .run(pipeline)
        .expect_value_eq(expected)
}

#[cfg(unix)]
#[rstest]
#[case::update(r#"ls | where name == plain.txt | update name {|f| $"(ansi green)($f.name)(ansi reset)" } | table"#, "\x1b[32mplain.txt\x1b[0m")]
#[case::link(
    "ls | where name == plain.txt | ansi link name | table",
    "\x1b]8;;plain.txt"
)]
#[case::replace(
    r#"ls | get name | str replace plain $"(ansi red)plain(ansi reset)" | table"#,
    "\x1b[31mplain\x1b[0m.txt"
)]
fn filename_display_preserves_added_styling(
    #[case] pipeline: &str,
    #[case] style: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.empty_file("a\tb")?;
    playground.empty_file("plain.txt")?;
    let shown = run_table_ansi(playground.path(), true, pipeline)?;
    assert!(shown.contains(style), "{shown:?}");
    assert!(!shown.contains(r"\u{1b}"), "{shown:?}");
    Ok(())
}

#[test]
fn joining_filenames_keeps_the_separator_after_collect(playground: Playground) -> Result {
    playground.empty_file("a")?;
    playground.empty_file("b")?;
    test()
        .cwd(playground.path())
        .run(r#"ls | get name | sort | str join "\n" | collect | table"#)
        .expect_value_eq("a\nb")
}

#[test]
fn cached_ls_matches_uncached_table_for_files_dirs_symlinks_unicode_and_flags(
    playground: Playground,
) -> Result {
    playground.empty_file("plain")?;
    playground.empty_file("code.rs")?;
    playground.empty_file("space name.txt")?;
    playground.empty_file("日本語_café.md")?;
    playground.dir("subdir")?;
    playground.empty_file("subdir/inner.rs")?;
    playground.symlink("code.rs", "good_link")?;
    // Create a temporary target first so `playground.symlink` works on Windows too, then remove it.
    playground.empty_file("dangling_target.txt")?;
    playground.symlink("dangling_target.txt", "broken_link")?;
    std::fs::remove_file(playground.path().join("dangling_target.txt"))?;

    let cwd = playground.path();
    let subdir = cwd.join("subdir");

    // `metadata set --path-columns [name]` clears the `PathMetadataCache`, forcing the
    // uncached `symlink_metadata` fallback path. Cached and uncached outputs must match
    // byte-for-byte for every listing variant, with OSC 8 both enabled and disabled.
    for osc8 in [false, true] {
        for (dir, cmd) in [
            (cwd, "ls"),
            (cwd, "ls -l"),
            (cwd, "ls -m"),
            (cwd, "ls -D ."),
            // Run `ls -D ..` from `subdir` so `..` resolves to this test's isolated playground
            // rather than the shared parent directory mutated by parallel tests.
            (subdir.as_path(), "ls -D .."),
            (cwd, "ls | sort-by size"),
            (cwd, "ls | select name"),
        ] {
            let cached = run_table_ansi(dir, osc8, &format!("{cmd} | table --width 120"))?;
            let uncached = run_table_ansi(
                dir,
                osc8,
                &format!("{cmd} | metadata set --path-columns [name] | table --width 120"),
            )?;
            assert_eq!(
                cached, uncached,
                "cached vs uncached table output differed for `{cmd}` (osc8={osc8})"
            );
        }

        // Single-record rendering (`handle_record` path) with abbreviation.
        let cached_rec = run_table_ansi(cwd, osc8, "ls | first | table -a 1 --width 120")?;
        let uncached_rec = run_table_ansi(
            cwd,
            osc8,
            "ls | first | metadata set --path-columns [name] | table -a 1 --width 120",
        )?;
        assert_eq!(
            cached_rec, uncached_rec,
            "handle_record cached vs uncached mismatch (osc8={osc8})"
        );
    }

    // Verify OSC 8 links are actually emitted when enabled and absent when disabled.
    let with_osc8 = run_table_ansi(cwd, true, "ls | table --width 120")?;
    let without_osc8 = run_table_ansi(cwd, false, "ls | table --width 120")?;
    assert!(with_osc8.contains("\x1b]8;;file://"));
    assert!(!without_osc8.contains("\x1b]8;;"));

    Ok(())
}

#[cfg(unix)]
#[test]
fn unix_literal_ndots_and_executable_with_extension_match_uncached(
    playground: Playground,
) -> Result {
    use std::os::unix::fs::PermissionsExt;

    playground.empty_file("...")?;
    playground.empty_file("script.rs")?;
    let script_path = playground.path().join("script.rs");
    let mut perms = std::fs::metadata(&script_path)?.permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms)?;

    let cwd = playground.path();
    for osc8 in [false, true] {
        let cached = run_table_ansi(cwd, osc8, "ls | table --width 120")?;
        let uncached = run_table_ansi(
            cwd,
            osc8,
            "ls | metadata set --path-columns [name] | table --width 120",
        )?;
        assert_eq!(cached, uncached);
        // `ex=1;38;5;203` must override `*.rs=0;38;5;48` for executable `script.rs`.
        assert!(
            cached.contains("\x1b[1;38;5;203m"),
            "expected executable style (ex) to override *.rs: {cached:?}"
        );
    }

    Ok(())
}

#[test]
fn fi_zero_preserves_default_color_over_string_color_config(playground: Playground) -> Result {
    playground.empty_file("plainfile")?;

    let code = "
        $env.LS_COLORS = 'fi=0'
        $env.config.color_config.string = 'red'
        $env.config.use_ansi_coloring = true
        $env.config.ls.use_ls_colors = true
        $env.config.shell_integration.osc8 = false
        $env.config.datetime_format.table = '%Y-%m-%d %H:%M:%S'
        ls | table --width 120
    ";
    let rendered: String = test().cwd(playground.path()).run(code)?;
    let uncached: String = test().cwd(playground.path()).run(code.replace(
        "ls | table",
        "ls | metadata set --path-columns [name] | table",
    ))?;
    assert_eq!(rendered, uncached);
    // Regular file with `fi=0` must be wrapped with default bg+fg (`49;39m`), overriding
    // tabled's outer red string style (`31m`).
    assert!(
        rendered.contains("\x1b[49;39mplainfile\x1b[0m"),
        "expected default bg+fg around plainfile, got: {rendered:?}"
    );
    assert!(!rendered.contains("\x1b[31mplainfile"));

    Ok(())
}

#[test]
fn ls_short_names_subdir_and_ds_use_entry_full_paths_for_colors_and_links(
    playground: Playground,
) -> Result {
    playground.dir("subdir/only_in_subdir")?;
    playground.empty_file("subdir/only_file.rs")?;
    // Add conflicting entries in `cwd` with the same basenames. Coloring must use the
    // metadata of the entries actually listed under `subdir`, not their `cwd` lookalikes.
    playground.empty_file("only_in_subdir")?;
    playground.dir("only_file.rs")?;

    let cwd = playground.path();

    // `ls -s subdir` lists basenames that do not resolve under `cwd`: colors and
    // links come from the cached per-entry metadata and full paths.
    let short_sub_colors = run_table_ansi(cwd, false, "ls -s subdir | table --width 120")?;
    assert!(
        short_sub_colors.contains("\x1b[38;5;81monly_in_subdir"),
        "`ls -s subdir` must color the listed directory as a directory: {short_sub_colors:?}"
    );
    assert!(
        !short_sub_colors.contains("\x1b[38;5;81monly_file.rs"),
        "`ls -s subdir` must not color the listed file using the cwd directory: {short_sub_colors:?}"
    );

    let short_sub_links = run_table_ansi(cwd, true, "ls -s subdir | table --width 120")?;
    assert!(
        short_sub_links.contains("/subdir/only_in_subdir"),
        "`ls -s subdir` links must point at the entry under subdir: {short_sub_links:?}"
    );

    // `ls -Ds` lists cwd's own basename (which does not exist as a child of cwd).
    let ds_colors = run_table_ansi(cwd, false, "ls -Ds | table --width 120")?;
    assert!(
        ds_colors.contains("\x1b[38;5;81m"),
        "`ls -Ds` must still color the listed directory: {ds_colors:?}"
    );
    let ds_links = run_table_ansi(cwd, true, "ls -Ds | table --width 120")?;
    assert!(
        ds_links.contains("\x1b]8;;file://"),
        "`ls -Ds` must link to the listed directory: {ds_links:?}"
    );

    Ok(())
}

#[test]
fn ls_short_names_from_multiple_dirs_do_not_mix_up_same_basenames(
    playground: Playground,
) -> Result {
    playground.empty_file("first/run.sh")?;
    playground.empty_file("second/run.sh")?;
    playground.dir("run.sh")?;

    let cwd = playground.path();
    // Collect rows before rendering so duplicate names are looked up after both
    // entries were inserted, unlike streaming output that renders row by row.
    let rendered = run_table_ansi(
        cwd,
        true,
        "ls -s first second | sort-by name | table --width 120",
    )?;
    assert_eq!(
        rendered.matches("run.sh").count(),
        2,
        "expected both listed rows: {rendered:?}"
    );
    assert!(
        !rendered.contains("/first/run.sh") && !rendered.contains("/second/run.sh"),
        "ambiguous same-named entries must not link to either directory: {rendered:?}"
    );
    assert!(
        !rendered.contains("file://"),
        "ambiguous same-named entries must not emit a clickable link: {rendered:?}"
    );

    Ok(())
}

#[test]
fn appending_prepending_or_unioning_ls_rows_clears_stale_path_cache(
    playground: Playground,
) -> Result {
    playground.empty_file("run.sh")?;
    playground.empty_file("sub/run.sh")?;

    let cwd = playground.path();
    for pipeline in [
        "ls -s sub | collect | append (ls run.sh) | table --width 120",
        "ls -s sub | collect | prepend (ls run.sh) | table --width 120",
        "ls -s sub | collect | union (ls run.sh) | table --width 120",
    ] {
        let rendered = run_table_ansi(cwd, true, pipeline)?;
        assert!(
            !rendered.contains("/sub/run.sh"),
            "rows merged with another listing must not link into the cached directory: {rendered:?} ({pipeline})"
        );
    }

    Ok(())
}

#[test]
fn ls_piped_through_find_renders_colors_links_and_icons_accurately(
    playground: Playground,
) -> Result {
    playground.empty_file("Cargo.toml")?;
    playground.dir("subdir")?;

    let cwd = playground.path();

    for cmd in [
        "ls | find Cargo | table --width 120",
        "ls | find file | table --width 120",
        "ls | find Cargo | table --icons --width 120",
        "ls | find file | table --icons --width 120",
    ] {
        let cached = run_table_ansi(cwd, true, cmd)?;
        let uncached_cmd =
            cmd.replacen("| table", "| metadata set --path-columns [name] | table", 1);
        let uncached = run_table_ansi(cwd, true, &uncached_cmd)?;
        assert_eq!(cached, uncached, "mismatch for `{cmd}`");
        assert!(
            cached.contains("\x1b]8;;file://"),
            "expected valid clickable link for `{cmd}`: {cached:?}"
        );
    }

    Ok(())
}

#[test]
fn mutated_ls_tables_fall_back_to_disk_metadata_accurately(playground: Playground) -> Result {
    playground.empty_file("alpha.rs")?;
    playground.dir("subdir")?;

    let cwd = playground.path();

    let pipelines = [
        // Appending a synthetic entry not seen by `ls` (cache miss -> fallback).
        r#"ls | append {name: "extra.rs", type: "file", size: 0b, modified: 2025-01-01T00:00:00Z} | table --width 120"#,
        // Mutating row via `each` claiming a real directory has `type: "file"`.
        r#"ls | each {|r| {name: "subdir", type: "file", size: $r.size, modified: $r.modified}} | table --width 120"#,
        // Renaming via `str replace`.
        r#"ls | str replace "alpha.rs" "subdir" name | table --width 120"#,
        // Updating `name` and `type`.
        r#"ls | update name "subdir" | table --width 120"#,
        r#"ls | update type "file" | table --width 120"#,
        // Non-string mutated `type` column.
        "ls | upsert type 123 | table --width 120",
    ];

    for pipeline in pipelines {
        let cached = run_table_ansi(cwd, true, pipeline)?;
        let uncached_pipeline =
            pipeline.replacen("| table", "| metadata set --path-columns [name] | table", 1);
        let uncached = run_table_ansi(cwd, true, &uncached_pipeline)?;
        assert_eq!(
            cached, uncached,
            "mismatch for mutated pipeline `{pipeline}`"
        );
    }

    Ok(())
}

#[test]
fn non_ls_metadata_set_uses_disk_stat_and_cannot_forge_cache(playground: Playground) -> Result {
    playground.dir("src")?;

    // Non-`ls` table with misleading `type: "file"` for an actual directory `src` must still
    // stat disk and color `src` as a directory (`38;5;81`).
    let rendered = run_table_ansi(
        playground.path(),
        false,
        r#"[{name: "src", type: "file"}] | metadata set --path-columns [name] | table --width 120"#,
    )?;
    assert!(
        rendered.contains("\x1b[38;5;81msrc\x1b[0m"),
        "expected directory color for src via disk stat, got: {rendered:?}"
    );

    // Closure form of `metadata set` also cannot forge or leak any internal cache.
    let via_closure = run_table_ansi(
        playground.path(),
        false,
        r#"[{name: "src", type: "file"}] | metadata set {|| {path_columns: [name]}} | table --width 120"#,
    )?;
    assert_eq!(rendered, via_closure);

    Ok(())
}

#[test]
fn table_icons_with_and_without_ansi_coloring_respects_nu_cwd(playground: Playground) -> Result {
    playground.dir("my_folder")?;
    playground.empty_file("main.rs")?;

    let cwd = playground.path();

    // Test both `use_ansi_coloring = false` (icons-only fast path) and `use_ansi_coloring = true`.
    // `test().cwd(cwd)` sets `$env.PWD` without changing the OS process cwd, verifying that
    // icons resolve relative to Nushell's cwd rather than OS cwd.
    for use_ansi in [false, true] {
        let code = format!(
            "
                $env.config.use_ansi_coloring = {use_ansi}
                $env.config.ls.use_ls_colors = true
                $env.config.shell_integration.osc8 = false
                $env.config.datetime_format.table = '%Y-%m-%d %H:%M:%S'
                ls | table --icons --width 120
            "
        );
        let cached: String = test().cwd(cwd).run(&code)?;
        let uncached_code = code.replace(
            "ls | table",
            "ls | metadata set --path-columns [name] | table",
        );
        let uncached: String = test().cwd(cwd).run(&uncached_code)?;
        assert_eq!(
            cached, uncached,
            "icons cached vs uncached mismatch (use_ansi={use_ansi})"
        );
        // Folder icon (\u{f115}) and Rust icon (\u{e68b}) must both be present.
        assert!(
            cached.contains('\u{f115}'),
            "expected directory icon for my_folder (use_ansi={use_ansi}): {cached:?}"
        );
        assert!(
            cached.contains('\u{e68b}'),
            "expected Rust icon for main.rs (use_ansi={use_ansi}): {cached:?}"
        );
        if !use_ansi {
            assert!(
                !cached.contains("\x1b["),
                "expected no ANSI escapes when use_ansi_coloring=false: {cached:?}"
            );
        }
    }

    Ok(())
}
