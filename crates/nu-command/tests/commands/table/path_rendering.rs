use nu_test_support::prelude::*;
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

#[test]
fn table_icons_theme_dark_light_and_default(playground: Playground) -> Result {
    playground.empty_file("README.md")?;
    playground.empty_file("main.rs")?;

    let cwd = playground.path();

    // devicons colors:
    // README.md (.md): dark #dddddd (221, 221, 221), light #4a4a4a (74, 74, 74), icon \u{f48a}
    // main.rs (.rs):   dark #dea584 (222, 165, 132), light #6f5242 (111, 82, 66), icon \u{e68b}
    let dark_md = "\x1b[38;2;221;221;221m\u{f48a}\x1b[0m";
    let light_md = "\x1b[38;2;74;74;74m\u{f48a}\x1b[0m";
    let dark_rs = "\x1b[38;2;222;165;132m\u{e68b}\x1b[0m";
    let light_rs = "\x1b[38;2;111;82;66m\u{e68b}\x1b[0m";

    let default_out = run_table_ansi(cwd, false, "ls | table --icons --width 120")?;
    let dark_out = run_table_ansi(
        cwd,
        false,
        "ls | table --icons --icon-theme dark --width 120",
    )?;
    let light_out = run_table_ansi(
        cwd,
        false,
        "ls | table --icons --icon-theme light --width 120",
    )?;
    let upper_light_out = run_table_ansi(
        cwd,
        false,
        "ls | table --icons --icon-theme LIGHT --width 120",
    )?;
    let uncached_light_out = run_table_ansi(
        cwd,
        false,
        "ls | metadata set --path-columns [name] | table --icons --icon-theme light --width 120",
    )?;

    assert_eq!(default_out, dark_out);
    assert_eq!(light_out, upper_light_out);
    assert_eq!(light_out, uncached_light_out);
    assert_ne!(dark_out, light_out);

    assert!(
        dark_out.contains(dark_md) && dark_out.contains(dark_rs),
        "expected dark devicon ANSI colors, got: {dark_out:?}"
    );
    assert!(
        !dark_out.contains(light_md) && !dark_out.contains(light_rs),
        "unexpected light devicon ANSI colors in dark output: {dark_out:?}"
    );
    assert!(
        light_out.contains(light_md) && light_out.contains(light_rs),
        "expected light devicon ANSI colors, got: {light_out:?}"
    );
    assert!(
        !light_out.contains(dark_md) && !light_out.contains(dark_rs),
        "unexpected dark devicon ANSI colors in light output: {light_out:?}"
    );

    // Single-record rendering (`handle_record` path) also honors `--icon-theme`.
    let record_dark = run_table_ansi(
        cwd,
        false,
        "ls README.md | first | table --icons --icon-theme dark --width 120",
    )?;
    let record_light = run_table_ansi(
        cwd,
        false,
        "ls README.md | first | table --icons --icon-theme light --width 120",
    )?;
    assert!(
        record_dark.contains(dark_md) && !record_dark.contains(light_md),
        "expected dark devicon in record table, got: {record_dark:?}"
    );
    assert!(
        record_light.contains(light_md) && !record_light.contains(dark_md),
        "expected light devicon in record table, got: {record_light:?}"
    );

    // `--icon-theme` without `--icons` does not emit icons.
    let no_icons = run_table_ansi(cwd, false, "ls | table --icon-theme light --width 120")?;
    assert!(
        !no_icons.contains('\u{f48a}') && !no_icons.contains('\u{e68b}'),
        "unexpected icons when --icons is not passed: {no_icons:?}"
    );

    Ok(())
}

#[test]
fn table_icons_theme_invalid_value_errors() -> Result {
    for (bad_theme, expected_actual) in [("solarized", "'solarized'"), ("''", "''")] {
        let err = test()
            .run(format!(
                "[[a]; [1]] | table --icons --icon-theme {bad_theme}"
            ))
            .expect_shell_error()?;
        match err {
            ShellError::InvalidValue { valid, actual, .. } => {
                assert_eq!(valid, "'dark' or 'light'");
                assert_eq!(actual, expected_actual);
            }
            other => panic!("expected InvalidValue, got {other:?}"),
        }
    }

    Ok(())
}
