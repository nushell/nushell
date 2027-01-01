use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn grid_errors_with_few_columns() -> Result {
    let error = test()
        .run("[123456] | grid --width 5")
        .expect_shell_error()?
        .generic_error()?;

    assert_eq!(&error, "Couldn't fit grid into 5 columns");
    Ok(())
}

#[rstest]
#[case::exact_width_with_default_separator("[aa bb cc]", 7, "aa │ cc\nbb │ \n")]
#[case::exact_width_when_smaller_layout_hits_separator_limit(
    "[1 2 3 4 5]",
    5,
    "1 │ 4\n2 │ 5\n3 │ \n"
)]
fn test_output_at_exact_width(
    #[case] code: &str,
    #[case] width: usize,
    #[case] expected: &str,
) -> Result {
    test()
        .run(format!("{code} | grid --width {width}"))
        .expect_value_eq(expected)
}

#[rstest]
#[case::empty_list("[]", "")]
#[case::list_of_string("[a b c]", "a │ b │ c\n")]
#[case::list_of_various_data_types(
    "[{a: b, c: d} a bc 1 23 true false null {key: value} [list]]",
    "{a: b, c: d} │ a │ bc │ 1 │ 23 │ true │ false │  │ {key: value} │ [list]\n"
)]
fn test_output_without_column_name(#[case] code: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!("{code} | grid --width 100"))
        .expect_value_eq(expected)
}

#[rstest]
#[case::table_with_name("[Darren Juhan Piep] | wrap name", "Darren │ Juhan │ Piep\n")]
fn test_output_with_column_name(#[case] code: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!("{code} | grid name --width 100"))
        .expect_value_eq(expected)
}

#[test]
fn grid_icons_theme_dark_light_and_default(playground: Playground) -> Result {
    playground.empty_file("README.md")?;
    playground.empty_file("main.rs")?;

    let cwd = playground.path();
    let run_grid = |pipeline: &str| -> Result<String> {
        let code = format!(
            "
                $env.config.use_ansi_coloring = true
                {pipeline}
            "
        );
        test().cwd(cwd).run(&code)
    };

    // devicons colors:
    // README.md (.md): dark #dddddd (221, 221, 221), light #4a4a4a (74, 74, 74), icon \u{f48a}
    // main.rs (.rs):   dark #dea584 (222, 165, 132), light #6f5242 (111, 82, 66), icon \u{e68b}
    let dark_md = "\x1b[38;2;221;221;221m\u{f48a}\x1b[0m";
    let light_md = "\x1b[38;2;74;74;74m\u{f48a}\x1b[0m";
    let dark_rs = "\x1b[38;2;222;165;132m\u{e68b}\x1b[0m";
    let light_rs = "\x1b[38;2;111;82;66m\u{e68b}\x1b[0m";

    // `ls` produces a ListStream. Default theme matches explicit `dark`.
    let default_out = run_grid("ls | sort-by name | grid --color --icons --width 100")?;
    let dark_out =
        run_grid("ls | sort-by name | grid --color --icons --icon-theme dark --width 100")?;
    let light_out =
        run_grid("ls | sort-by name | grid --color --icons --icon-theme light --width 100")?;
    let upper_light_out =
        run_grid("ls | sort-by name | grid --color --icons --icon-theme LIGHT --width 100")?;

    assert_eq!(default_out, dark_out);
    assert_eq!(light_out, upper_light_out);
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

    // Value::List path also honors `--icon-theme`.
    let list_dark = run_grid("['README.md' 'main.rs'] | grid --color --icons --width 100")?;
    let list_light =
        run_grid("['README.md' 'main.rs'] | grid --color --icons --icon-theme light --width 100")?;
    assert!(
        list_dark.contains(dark_md) && list_dark.contains(dark_rs),
        "expected dark devicon ANSI colors for Value::List, got: {list_dark:?}"
    );
    assert!(
        list_light.contains(light_md) && list_light.contains(light_rs),
        "expected light devicon ANSI colors for Value::List, got: {list_light:?}"
    );

    // `--icon-theme` without `--icons` does not emit icons.
    let no_icons = run_grid("ls | sort-by name | grid --color --icon-theme light --width 100")?;
    assert!(
        !no_icons.contains('\u{f48a}') && !no_icons.contains('\u{e68b}'),
        "unexpected icons when --icons is not passed: {no_icons:?}"
    );

    Ok(())
}

#[test]
fn grid_icons_theme_invalid_value_errors() -> Result {
    for (bad_theme, expected_actual) in [("solarized", "'solarized'"), ("''", "''")] {
        let err = test()
            .run(format!(
                "['README.md'] | grid --icons --color --icon-theme {bad_theme}"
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
