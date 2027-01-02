use nu_experimental::NATIVE_CLIP;
use nu_test_support::prelude::*;
use rstest::rstest;

// Note: These tests might slightly overlap with tests/scope/mod.rs

#[test]
fn help_commands_length() -> Result {
    test()
        .run("help commands | length | $in > 0")
        .expect_value_eq(true)
}

#[test]
fn help_shows_signature() -> Result {
    let mut tester = test();

    let outcome: String = tester.run("help str distance")?;
    assert_contains("Input/output types", &outcome);

    // don't show signature for parser keyword
    let outcome: String = tester.run("help alias")?;
    assert!(!outcome.contains("Input/output types"));

    let outcome: String = tester.run("help try | ansi strip")?;
    assert_contains(r#""catch" + <oneof<closure(), closure(any)>>"#, &outcome);
    assert_contains(r#""finally" + <oneof<closure(), closure(any)>>"#, &outcome);

    let outcome: String = tester.run("alias t = try; help commands t | ansi strip")?;
    assert_contains(
        "> t <try_block> (catch <catch>) (finally <finally>)",
        &outcome,
    );

    let outcome: String =
        tester.run("alias bound = try { 42 }; help commands bound | ansi strip")?;
    assert_contains("> bound (catch <catch>) (finally <finally>)", &outcome);

    let outcome: String =
        tester.run("alias tf = try {} finally {}; help commands tf | ansi strip")?;
    assert!(outcome.lines().any(|line| line.trim() == "> tf"));

    Ok(())
}

#[test]
fn help_aliases() -> Result {
    let mut tester = test();
    let () = tester.run("alias SPAM = print 'spam'")?;
    tester
        .run("help aliases | where name == SPAM | length")
        .expect_value_eq(1)
}

#[test]
fn help_alias_description_1(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "
            # line1
            alias SPAM = print 'spam'
        ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("source spam.nu")?;
    tester
        .run("help aliases | where name == SPAM | get 0.description")
        .expect_value_eq("line1")
}

#[test]
fn help_alias_description_2() -> Result {
    let mut tester = test();
    let () = tester.run("alias SPAM = print 'spam'  # line2")?;
    tester
        .run("help aliases | where name == SPAM | get 0.description")
        .expect_value_eq("line2")
}

#[test]
fn help_alias_description_3(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "
            # line1
            alias SPAM = print 'spam' # line2
        ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("source spam.nu")?;
    let outcome: String = tester.run("help aliases | where name == SPAM | get 0.description")?;

    assert_contains("line1", &outcome);
    assert_contains("line2", &outcome);
    Ok(())
}

#[test]
fn help_alias_name(playground: Playground) -> Result {
    // Regression test for #18351 — ensure the alias name "SPAM" appears in
    // `help aliases SPAM` output, not the target command name "print"
    playground.file(
        "spam.nu",
        "
            # line1
            alias SPAM = print 'spam' # line2
        ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("source spam.nu")?;
    let outcome: String = tester.run("help aliases SPAM")?;

    assert_contains("line1", &outcome);
    assert_contains("line2", &outcome);
    assert_contains("SPAM", &outcome);
    assert_contains("print 'spam'", &outcome);
    Ok(())
}

#[test]
fn help_alias_name_f(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "
            # line1
            alias SPAM = print 'spam' # line2
        ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("source spam.nu")?;
    let outcome: String = tester.run("help aliases -f SPAM | get 0.description")?;

    assert_contains("line1", &outcome);
    assert_contains("line2", &outcome);
    Ok(())
}

#[test]
fn help_export_alias_name_single_word(playground: Playground) -> Result {
    // #18351: same as help_alias_name but for export alias
    playground.file(
        "spam.nu",
        "
            # line1
            export alias SPAM = print 'spam' # line2
        ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu SPAM")?;
    let outcome: String = tester.run("help aliases SPAM")?;

    assert_contains("line1", &outcome);
    assert_contains("line2", &outcome);
    assert_contains("SPAM", &outcome);
    assert_contains("print 'spam'", &outcome);
    Ok(())
}

#[test]
fn help_export_alias_name_multi_word(playground: Playground) -> Result {
    // #18351: same as help_alias_name but for multi-word export alias
    playground.file(
        "spam.nu",
        "
            # line1
            export alias SPAM = print 'spam' # line2
        ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu")?;
    let outcome: String = tester.run("help aliases spam SPAM")?;

    assert_contains("line1", &outcome);
    assert_contains("line2", &outcome);
    assert_contains("SPAM", &outcome);
    assert_contains("print 'spam'", &outcome);
    Ok(())
}

#[test]
fn help_alias_name_external(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "
            # line1
            alias SPAM = ^echo 'spam' # line2
        ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("source spam.nu")?;
    let outcome: String = tester.run("help aliases SPAM")?;

    assert_contains("line1", &outcome);
    assert_contains("line2", &outcome);
    assert_contains("SPAM", &outcome);
    assert_contains("^echo 'spam'", &outcome);
    Ok(())
}

#[test]
fn help_export_alias_name_external(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "
            # line1
            export alias SPAM = ^echo 'spam' # line2
        ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu SPAM")?;
    let outcome: String = tester.run("help aliases SPAM")?;

    assert_contains("line1", &outcome);
    assert_contains("line2", &outcome);
    assert_contains("SPAM", &outcome);
    assert_contains("^echo 'spam'", &outcome);
    Ok(())
}

#[test]
fn help_module_description_1(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "
            # line1
            module SPAM {
                # line2
            } #line3
        ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("source spam.nu")?;
    let outcome: String = tester.run("help modules | where name == SPAM | get 0.description")?;

    assert_contains("line1", &outcome);
    assert_contains("line2", &outcome);
    assert_contains("line3", &outcome);
    Ok(())
}

#[test]
fn help_module_description_ignores_leading_shebang(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "\
                #!/usr/bin/env nu
                
                # module_line1
                #
                # module_line2
                
                export def foo [] {}
            ",
    )?;

    let mut tester = test().cwd(playground.path());
    let description: String =
        tester.run("use spam.nu *; help modules | where name == spam | get 0.description")?;
    assert_eq!(description, "module_line1");
    Ok(())
}

#[test]
fn help_module_name(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "
            # line1
            module SPAM {
                # line2
            } #line3
        ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("source spam.nu")?;
    let outcome: String = tester.run("help modules SPAM")?;

    assert_contains("line1", &outcome);
    assert_contains("line2", &outcome);
    assert_contains("line3", &outcome);
    assert_contains("SPAM", &outcome);
    Ok(())
}

#[test]
fn help_module_sorted_decls(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "
            module SPAM {
                export def z [] {}
                export def a [] {}
            }
        ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("source spam.nu")?;
    let outcome: String = tester.run("help modules SPAM")?;

    assert_contains("a, z", &outcome);
    Ok(())
}

#[test]
fn help_module_sorted_aliases(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "
            module SPAM {
                export alias z = echo 'z'
                export alias a = echo 'a'
            }
        ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("source spam.nu")?;
    let outcome: String = tester.run("help modules SPAM")?;

    assert_contains("a, z", &outcome);
    Ok(())
}

#[test]
fn help_description_extra_description_command(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "
                # module_line1
                #
                # module_line2
                
                # def_line1
                #
                # def_line2
                export def foo [] {}
            ",
    )?;
    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;

    let outcome: String = tester.run("help modules spam")?;
    assert_contains("module_line1", &outcome);
    assert_contains("module_line2", &outcome);

    let outcome: String = tester.run("help modules | where name == spam | get 0.description")?;
    assert_contains("module_line1", &outcome);
    assert!(!outcome.contains("module_line2"));

    let outcome: String = tester.run("help commands foo")?;
    assert_contains("def_line1", &outcome);
    assert_contains("def_line2", &outcome);

    let outcome: String = tester.run("help commands | where name == foo | get 0.description")?;
    assert_contains("def_line1", &outcome);
    assert!(!outcome.contains("def_line2"));
    Ok(())
}

#[test]
fn help_description_extra_description_alias(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "
                # module_line1
                #
                # module_line2
                
                # alias_line1
                #
                # alias_line2
                export alias bar = echo 'bar'
            ",
    )?;
    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;

    let outcome: String = tester.run("help modules spam")?;
    assert_contains("module_line1", &outcome);
    assert_contains("module_line2", &outcome);

    let outcome: String = tester.run("help modules | where name == spam | get 0.description")?;
    assert_contains("module_line1", &outcome);
    assert!(!outcome.contains("module_line2"));

    let outcome: String = tester.run("help aliases bar")?;
    assert_contains("alias_line1", &outcome);
    assert_contains("alias_line2", &outcome);

    let outcome: String = tester.run("help aliases | where name == bar | get 0.description")?;
    assert_contains("alias_line1", &outcome);
    assert!(!outcome.contains("alias_line2"));
    Ok(())
}

#[test]
fn help_modules_main_1() -> Result {
    let mut tester = test();
    let () = tester.run(
        "module spam {
            export def main [] { 'foo' };
        }",
    )?;
    let outcome: String = tester.run("help spam")?;
    assert_contains("  spam", &outcome);
    Ok(())
}

#[test]
fn help_modules_main_2() -> Result {
    let mut tester = test();
    let () = tester.run(
        "module spam {
            export def main [] { 'foo' };
        }",
    )?;
    tester
        .run("help modules | where name == spam | get 0.commands.0.name")
        .expect_value_eq("spam")
}

/// `<cmd> --help` and `help <cmd>` show the same usage line for a module's commands.
#[rstest]
#[case::main("spam", "> spam <x>")]
#[case::command("spam prefix", "> spam prefix <p>")]
#[case::main_subcommand("spam main sub", "> spam main sub")]
fn help_flag_shows_module_qualified_usage(#[case] command: &str, #[case] usage: &str) -> Result {
    let mut tester = test();
    let () = tester.run(
        r#"module spam {
            export def main [x: int] { $x }
            export def prefix [p: string] { $p }
            export def "main sub" [] {}
        }"#,
    )?;
    let () = tester.run("use spam")?;
    let from_flag: String = tester.run(format!("{command} --help | ansi strip"))?;
    let from_help: String = tester.run(format!("help {command} | ansi strip"))?;

    assert_contains(usage, &from_flag);
    assert_eq!(from_flag, from_help);
    Ok(())
}

/// A command in scope by two names shows the one it is called by.
#[rstest]
#[case::qualified("spam prefix")]
#[case::plain("prefix")]
fn help_flag_shows_the_name_the_command_is_called_by(#[case] command: &str) -> Result {
    let mut tester = test();
    let () = tester.run("module spam { export def prefix [p: string] { $p } }")?;
    let () = tester.run("use spam; use spam prefix")?;
    let help: String = tester.run(format!("{command} --help | ansi strip"))?;
    assert_contains(format!("  > {command} <p>"), &help);
    Ok(())
}

/// Only the usage line shows the called name, not a `> name` in the description.
#[rstest]
#[case::name_only("> prefix foo")]
#[case::like_the_usage_line("> prefix <p>")]
fn help_keeps_the_command_name_in_the_description(#[case] line: &str) -> Result {
    let mut tester = test();
    let () = tester.run(format!(
        "module spam {{
            # Run it as:
            # {line}
            export def prefix [p: string] {{}}
        }}"
    ))?;
    let () = tester.run("use spam")?;
    for help_command in ["spam prefix --help", "help spam prefix"] {
        let help: String = tester.run(format!("{help_command} | ansi strip"))?;
        assert_contains(format!("Run it as:\n{line}\n"), &help);
        assert_contains("Usage:\n  > spam prefix <p>", &help);
    }
    Ok(())
}

#[test]
fn help_commands_shows_overlay_name_for_module_decls(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "
            # exported function
            export def prefix [prefix: string] { $prefix }
        ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu")?;
    tester
        .run(r#"help commands | where name == "spam prefix" | length"#)
        .expect_value_eq(1)
}

// Regression tests for #11657: an alias reuses the signature of the command it wraps. An alias of
// a subcommand is listed under the name it's called by, says what it runs, and sorts right after
// the subcommand it wraps.
#[rstest]
#[case::custom_command(
    r#"def foo [] {}; def "foo bar" [] {}; alias fb = foo bar; help foo | ansi strip"#,
    "foo bar (custom)",
    "fb (alias) - Alias for `foo bar`"
)]
#[case::builtin_command(
    "alias st = str trim; help str | ansi strip",
    "str trim - ",
    "st (alias) - Alias for `str trim`"
)]
#[case::module_alias(
    r#"
        module spam {
            export def foo [] {}
            export def "foo bar" [] {}
            export alias fb = foo bar
        }
        use spam
        help spam foo | ansi strip
    "#,
    "foo bar (custom)",
    "spam fb (alias) - Alias for `foo bar`"
)]
// A doc comment replaces the alias's description, but the list still says what the alias runs.
#[case::doc_comment(
    "
        # trim both ends
        alias st = str trim
        help str | ansi strip
    ",
    "str trim - ",
    "st (alias) - Alias for `str trim`"
)]
// The list has one line per entry, so an expansion written over several lines is joined.
#[case::multiline_expansion(
    r#"
        def foo [] {}
        def "foo bar" [x] {}
        alias fm = foo bar (
            'a'
        )
        help foo | ansi strip
    "#,
    "foo bar (custom)",
    "fm (alias) - Alias for `foo bar ( 'a' )`"
)]
// With color, the expansion is highlighted as a whole, so its own backticks aren't left over.
#[case::backticks_in_expansion(
    r#"
        $env.config.use_ansi_coloring = true
        def foo [] {}
        def "foo bar" [x] {}
        alias fq = foo bar `x y`
        help foo | ansi strip
    "#,
    "foo bar (custom)",
    "fq (alias) - Alias for foo bar `x y`"
)]
fn help_subcommands_list_alias_after_wrapped_subcommand(
    #[case] code: &str,
    #[case] wrapped: &str,
    #[case] alias_line: &str,
) -> Result {
    let outcome: String = test().run(code)?;
    let lines: Vec<&str> = outcome.lines().map(str::trim).collect();
    let wrapped_at = lines
        .iter()
        .position(|line| line.starts_with(wrapped))
        .unwrap_or_else(|| panic!("no `{wrapped}` line in:\n{outcome}"));
    assert_eq!(
        lines.get(wrapped_at + 1),
        Some(&alias_line),
        "got:\n{outcome}"
    );
    Ok(())
}

#[rstest]
#[case::help_command("help str")]
#[case::help_flag("str --help")]
#[case::shadowed_builtin("alias str = print; help %str")]
#[case::unrelated_alias(r#"alias "std assert str" = str; help str"#)]
fn help_str_omits_std_assert_subcommand(#[case] help: &str) -> Result {
    let outcome: String = test().run(format!(
        "use std; alias sc = std assert str contains; {help} | ansi strip"
    ))?;
    assert_contains("str contains - ", &outcome);
    assert_contains_not("str contains (custom)", &outcome);
    assert_contains_not("sc (alias)", &outcome);
    Ok(())
}

#[rstest]
#[case::module_command("help first foo")]
#[case::alias("help ff")]
#[case::hidden_parent("hide \"first foo\"; help ff")]
#[case::glob_import("use second *; help first foo")]
#[case::short_alias("use second *; alias foo = first foo; help first foo")]
#[case::hidden_alias_target(r#"use second *; alias foo = first foo; hide "first foo"; help foo"#)]
#[case::rebound_target(
    r#"use second *; alias foo = first foo; alias "first foo" = foo; help first foo"#
)]
#[case::indirect_alias(
    r#"use first [foo]; alias f = first foo; alias "first foo" = f; help first foo"#
)]
#[case::same_name_alias(r#"alias "first foo" = first foo; help first foo"#)]
#[case::module_alias(r#"alias "first foo" = first f; help first foo"#)]
#[case::module_alias_flag(r#"alias "first foo" = first f; first foo --help"#)]
fn help_lists_subcommands_from_the_selected_module(#[case] help: &str) -> Result {
    let outcome: String = test().run(format!(
        r#"
        module first {{
            export def foo [] {{}}
            export def "foo own" [] {{}}
            export alias f = foo
        }}
        module second {{
            export def foo [] {{}}
            export def "foo other" [] {{}}
        }}
        use first
        use second
        alias ff = first foo
        alias fo = first foo own
        alias so = second foo other
        {help} | ansi strip
        "#
    ))?;
    assert_contains("foo own (custom)", &outcome);
    assert_contains("fo (alias)", &outcome);
    assert_contains_not("foo other (custom)", &outcome);
    assert_contains_not("so (alias)", &outcome);
    Ok(())
}

#[test]
fn help_alias_of_module_extern_lists_its_subcommands() -> Result {
    let outcome: String = test().run(
        r#"
        module gc {
            export extern git []
            export extern "git push" []
            export def "git mine" [] {}
        }
        use gc
        alias g = gc git
        help g | ansi strip
        "#,
    )?;
    assert_contains("git push", &outcome);
    assert_contains("git mine (custom)", &outcome);
    Ok(())
}

#[rstest]
#[case::hidden(
    r#"
        def foo [] {}
        def "foo bar" [] {}
        alias fb = foo bar
        hide "foo bar"
        help foo | ansi strip
    "#
)]
#[case::selective_import(
    r#"
        module m { export def foo [] {}; export def "foo bar" [] {}; export alias fb = foo bar }
        use m [foo fb]
        help foo | ansi strip
    "#
)]
fn help_lists_visible_alias_without_its_subcommand(#[case] code: &str) -> Result {
    let outcome: String = test().run(code)?;
    assert_contains("fb (alias) - Alias for `foo bar`", &outcome);
    assert_contains_not("foo bar (custom)", &outcome);
    Ok(())
}

#[rstest]
#[case::same_name_alias("alias foo = foo; foo --help")]
#[case::indirect_alias("alias f = foo; alias foo = f; help foo")]
#[case::rebound_alias("alias f = foo; alias foo = f; alias f = ls; help foo")]
#[case::rebound_chain("alias f = foo; alias g = f; alias foo = g; alias f = ls; foo --help")]
#[case::new_overlay("overlay new dev; def foo [] {}; help foo")]
#[case::hide_first("hide foo; overlay new dev; def foo [] {}; help foo")]
#[case::hide_in_overlay("overlay new dev; hide foo; def foo [] {}; foo --help")]
#[case::same_overlay("alias saved = foo; def foo [] {}; help saved")]
#[case::same_overlay_flag("alias saved = foo; def foo [] {}; saved --help")]
#[case::saved_alias("alias saved = foo; overlay new dev; def foo [] {}; help saved")]
#[case::replacement("module m { export def foo [] {} }; overlay use m; foo --help")]
#[case::hidden_parent("alias f = foo; hide foo; help f")]
fn help_lists_subcommands_when_parent_is_shadowed_or_hidden(#[case] help: &str) -> Result {
    let mut tester = test();
    let () = tester.run(r#"def foo [] {}; def "foo bar" [] {}"#)?;
    let outcome: String = tester.run(format!("{help} | ansi strip"))?;
    assert_contains("foo bar (custom)", &outcome);
    Ok(())
}

#[rstest]
#[case::module("module m { export def update [] {} }; overlay use m")]
#[case::hidden("overlay new dev; hide update; def update [] {}")]
fn help_lists_builtin_subcommand_after_overlay_redefines_parent(#[case] setup: &str) -> Result {
    let outcome: String = test().run(format!("{setup}; help update | ansi strip"))?;
    assert_contains("update cells - ", &outcome);
    Ok(())
}

#[rstest]
#[case::builtin("help update", true)]
#[case::saved_alias("help f", false)]
fn help_lists_callable_children_of_revealed_builtin(
    #[case] help: &str,
    #[case] builtin: bool,
) -> Result {
    let outcome: String = test().run(format!(
        r#"
        module top {{
            export def update [] {{}}
            export def "update upper" [] {{}}
        }}
        overlay use top
        alias f = update
        hide update
        {help} | ansi strip
        "#,
    ))?;
    assert_contains("update upper (custom)", &outcome);
    assert_eq!(outcome.contains("update cells - "), builtin);
    Ok(())
}

#[rstest]
#[case("str", "join")]
#[case("into", "record")]
#[case("str", "reverse")]
fn help_distinguishes_builtin_parents(#[case] module: &str, #[case] parent: &str) -> Result {
    let outcome: String = test().run(format!(
        r#"module {module} {{ export def "{parent} foo" [] {{}} }}; use {module}; help {parent} | ansi strip"#
    ))?;
    assert_contains_not(format!("{parent} foo (custom)"), &outcome);
    Ok(())
}

#[rstest]
#[case::revealed_parent("help foo", true)]
#[case::hidden_parent("help f", false)]
fn help_lists_callable_children_of_revealed_parent(
    #[case] help: &str,
    #[case] revealed: bool,
) -> Result {
    let outcome: String = test().run(format!(
        r#"
        def foo [] {{}}
        def "foo lower" [] {{}}
        module top {{
            export def foo [] {{}}
            export def "foo upper" [] {{}}
        }}
        overlay use top
        alias f = foo
        hide foo
        {help} | ansi strip
        "#,
    ))?;
    assert_contains("foo upper (custom)", &outcome);
    assert_eq!(outcome.contains("foo lower (custom)"), revealed);
    Ok(())
}

#[test]
fn help_keeps_alias_of_redefined_custom_subcommand() -> Result {
    let mut tester = test();
    let () = tester.run(r#"def foo [] {}; def "foo bar" [] { "old" }; alias fb = foo bar"#)?;
    let outcome: String = tester.run(r#"def "foo bar" [] { "new" }; help foo | ansi strip"#)?;
    assert_contains("foo bar (custom)", &outcome);
    assert_contains("fb (alias)", &outcome);
    tester.run("fb").expect_value_eq("old")
}

#[rstest]
#[case::plain("update cells")]
#[case::forced_builtin("%update cells")]
fn help_keeps_alias_of_hidden_builtin_under_custom_parent(#[case] target: &str) -> Result {
    let outcome: String = test().run(format!(
        r#"
        module m {{ export alias uc = {target} }}
        use m *
        def update [] {{}}
        hide "update cells"
        help update | ansi strip
        "#
    ))?;
    assert_contains("uc (alias)", &outcome);
    Ok(())
}

#[rstest]
#[case::alias_prefix(
    r#"module lib { export def "foo bar" [] {} }; use lib *; def foo [] {}; alias f = foo; alias fb = f bar"#,
    "fb (alias)"
)]
#[case::custom(
    r#"module m { export def "foo bar" [] {} }; use m *; def foo [] {}; alias fb = foo bar"#,
    "fb (alias)"
)]
#[case::outer(
    r#"def foo [] {}; def "foo bar" [] {}; module m { export alias fb = foo bar }; use m"#,
    "m fb (alias)"
)]
#[case::unrelated_import(
    r#"module lib { export def "foo bar" [] {}; export def x [] {} }
       use lib *
       def foo [] {}
       module m { use lib [x]; export alias fb = foo bar }
       use m"#,
    "m fb (alias)"
)]
fn help_keeps_alias_after_target_is_hidden(#[case] setup: &str, #[case] expected: &str) -> Result {
    let mut tester = test();
    let () = tester.run(setup)?;
    let outcome: String = tester.run(r#"hide "foo bar"; help foo | ansi strip"#)?;
    assert_contains(expected, &outcome);
    Ok(())
}

#[rstest]
#[case::glob("use lib *")]
#[case::selective(r#"use lib ["foo bar"]"#)]
fn help_scopes_alias_of_private_import(#[case] import: &str) -> Result {
    let mut tester = test();
    let () = tester.run(format!(
        r#"
        module lib {{ export def "foo bar" [] {{}} }}
        module other {{ {import}; export def foo [] {{}}; export alias ob = foo bar }}
        use other
        def foo [] {{}}
        "#
    ))?;
    let local: String = tester.run("help foo | ansi strip")?;
    let qualified: String = tester.run("help other foo | ansi strip")?;
    assert_contains_not("ob (alias)", &local);
    assert_contains("other ob (alias)", &qualified);
    Ok(())
}

#[rstest]
#[case::glob("use m *; help foo", "fb (alias)")]
#[case::qualified("use m; help m foo", "m fb (alias)")]
fn help_lists_exported_alias_of_private_subcommand(
    #[case] help: &str,
    #[case] expected: &str,
) -> Result {
    let outcome: String = test().run(format!(
        r#"
        module m {{ def "foo bar" [] {{}}; export def foo [] {{}}; export alias fb = foo bar }}
        module other {{ def "foo bar" [] {{}}; export def foo [] {{}}; export alias ob = foo bar }}
        use other
        {help} | ansi strip
        "#
    ))?;
    assert_contains(expected, &outcome);
    assert_contains_not("ob (alias)", &outcome);
    assert_contains_not("foo bar (custom)", &outcome);
    Ok(())
}

#[rstest]
#[case::help("help saved")]
#[case::flag("saved --help")]
fn help_keeps_glob_imported_children_after_redefinition(#[case] help: &str) -> Result {
    let outcome: String = test().run(format!(
        r#"
        module base {{ export def foo [] {{}}; export def "foo bar" [] {{}} }}
        use base *
        alias saved = foo
        def foo [] {{}}
        {help} | ansi strip
        "#
    ))?;
    assert_contains("foo bar (custom)", &outcome);
    Ok(())
}

#[rstest]
#[case::local(r#"def a [] {}; def "a foo" [] {}; def "a foo own" [] {}"#)]
#[case::local_child(
    r#"module m { export def a [] {}; export def "a foo" [] {} }; use m *; def "a foo own" [] {}"#
)]
#[case::imported(
    r#"module m { export def a [] {}; export def "a foo" [] {}; export def "a foo own" [] {} }; use m *"#
)]
fn help_follows_alias_prefix(#[case] setup: &str, #[values(false, true)] flag: bool) -> Result {
    let help = if flag { "a foo --help" } else { "help a foo" };
    let outcome: String = test().run(format!(
        r#"
        {setup}
        alias f = a
        alias "a foo" = f foo
        {help} | ansi strip
        "#
    ))?;
    assert_contains("a foo own (custom)", &outcome);
    Ok(())
}

#[rstest]
#[case::hidden("alias f = foo; hide foo; help f")]
#[case::revealed("module higher { export def foo [] {} }; overlay use higher; hide foo; help foo")]
fn help_lists_overlay_extension_of_hidden_parent(#[case] help: &str) -> Result {
    let outcome: String = test().run(format!(
        r#"
        def foo [] {{}}
        module top {{ export def "foo upper" [] {{}} }}
        overlay use top
        {help} | ansi strip
        "#,
    ))?;
    assert_contains("foo upper (custom)", &outcome);
    Ok(())
}

#[test]
fn help_lists_extern_subcommands_through_same_name_alias() -> Result {
    let outcome: String = test().run(
        r#"
        extern jj []
        extern "jj log" []
        def "jj mine" [] {}
        alias jj = jj --no-pager
        help jj | ansi strip
        "#,
    )?;
    assert_contains("jj log", &outcome);
    assert_contains("jj mine (custom)", &outcome);
    Ok(())
}

#[test]
fn help_lists_alias_of_shadowed_builtin_subcommand() -> Result {
    let outcome: String = test().run(
        r#"
        alias st = str trim
        def "str trim" [] {}
        help str | ansi strip
        "#,
    )?;
    assert_contains("str trim (custom)", &outcome);
    assert_contains("st (alias) - Alias for `str trim`", &outcome);
    Ok(())
}

#[test]
fn help_lists_alias_when_overlay_subcommand_is_hidden() -> Result {
    let outcome: String = test().run(
        r#"
        module temp { export def "str trim" [] {} }
        alias st = str trim
        overlay use temp
        hide "str trim"
        help str | ansi strip
        "#,
    )?;
    assert_contains("str trim - ", &outcome);
    assert_contains("st (alias)", &outcome);
    Ok(())
}

// A hidden subcommand can't be called, so it isn't listed.
#[rstest]
#[case::alias(
    r#"def foo [] {}; def "foo bar" [] {}; alias fb = foo bar; hide fb; help foo | ansi strip"#,
    "fb ("
)]
#[case::custom_command(
    r#"def foo [] {}; def "foo bar" [] {}; def "foo qux" [] {}; hide "foo qux"; help foo | ansi strip"#,
    "foo qux ("
)]
fn help_subcommands_omit_hidden_subcommand(#[case] code: &str, #[case] hidden: &str) -> Result {
    let outcome: String = test().run(code)?;
    assert_contains("foo bar (custom)", &outcome);
    assert_contains_not(hidden, &outcome);
    Ok(())
}

#[rstest]
#[case::top_level(
    r#"
        def foo [] {}
        def "foo bar" [] {}
        alias "foo baz" = foo bar
        help foo | ansi strip
    "#
)]
// Module subcommands are listed under their bare names (`foo bar`, not `spam foo bar`); that is
// the module-scoping TODO in `get_command_documentation` (#11447), not something this test pins.
#[case::module_prefixed(
    r#"
        module spam {
            export def foo [] {}
            export def "foo bar" [] {}
            export alias "foo baz" = foo bar
        }
        use spam
        help spam foo | ansi strip
    "#
)]
fn help_subcommands_list_alias_under_its_own_name(#[case] code: &str) -> Result {
    let outcome: String = test().run(code)?;
    let lines: Vec<&str> = outcome.lines().map(str::trim).collect();
    assert_eq!(
        lines
            .iter()
            .skip_while(|line| !line.starts_with("foo bar (custom)"))
            .take(2)
            .copied()
            .collect::<Vec<_>>(),
        [
            "foo bar (custom) -",
            "foo baz (alias) - Alias for `foo bar`"
        ],
        "got:\n{outcome}"
    );
    Ok(())
}

#[test]
#[exp(NATIVE_CLIP)]
fn clip_command_shows_module_qualified_decls_after_use() -> Result {
    // Ensure running `clip` shows module-qualified subcommands like `clip prefix` after `use std/clip`.
    let outcome: String = test().run("use std/clip; clip")?;
    assert_contains("clip prefix", &outcome);
    Ok(())
}
#[test]
fn help_module_lists_exported_type_aliases() -> Result {
    let code = "
        module geo {
            type Private = int
            export type Point = int
            export type Id = int
        }
        help modules geo
    ";

    let outcome: String = test().run(code)?;
    assert_contains("Exported type aliases:\n  Id, Point", &outcome);
    assert_contains_not("Private", &outcome);
    Ok(())
}

#[test]
fn nothing_type_annotation() -> Result {
    let mut tester = test();
    let () = tester.run("def foo []: nothing -> nothing {}")?;
    tester
        .run("help commands | where name == foo | get input_output.0.output.0")
        .expect_value_eq("nothing")
}

#[test]
fn help_has_no_trailing_newline() -> Result {
    test()
        .run(r#"help drop column | str ends-with "\n""#)
        .expect_value_eq(false)
}

#[test]
fn help_example_results_show_dates_as_timestamps() -> Result {
    let code = "
        @example 'dates' { stamps } --result [2025-03-29T12:33:00.5-04:00 {at: 2000-01-01T00:00:00Z}]
        def stamps [] {}
        help stamps | ansi strip
    ";

    let outcome: String = test().run(code)?;
    assert_contains("2025-03-29T12:33:00.500-04:00", &outcome);
    assert_contains("2000-01-01T00:00:00+00:00", &outcome);
    assert_contains_not("ago", &outcome);
    Ok(())
}

#[test]
fn table_still_shows_relative_dates() -> Result {
    let outcome: String = test().run("[2025-03-29T12:33:00-04:00] | table | ansi strip")?;
    assert_contains("ago", &outcome);
    assert_contains_not("2025", &outcome);
    Ok(())
}

#[rstest]
#[case::same_name(r#"alias open = open --raw; help commands "open foo""#)]
#[case::growing_name(r#"alias str = str trim; help commands "str foo""#)]
fn help_commands_alias_resolution_terminates(#[case] code: &str) -> Result {
    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(err, ShellError::CommandNotFound { .. }));
    Ok(())
}

#[test]
fn help_commands_resolves_alias_subcommand() -> Result {
    let text: String = test().run(r#"alias st = str; help commands "st trim" | ansi strip"#)?;
    assert_contains("st trim", &text);
    Ok(())
}

#[rstest]
#[case::unannotated("def foo [--bar] {}", true)]
#[case::explicit_any("def foo []: any -> any {}", false)]
fn help_custom_command_input_output_types(#[case] def: &str, #[case] inline: bool) -> Result {
    let outcome: String = test().run(format!("{def}; help foo | ansi strip"))?;
    assert_eq!(
        outcome.contains("Input/output types: any -> any"),
        inline,
        "unexpected help output:\n{outcome}"
    );
    assert_eq!(
        outcome.contains("Input/output types:\n"),
        !inline,
        "unexpected help output:\n{outcome}"
    );
    Ok(())
}

// Regression tests for #10707: a module's `export def main` is invoked under the module name,
// so `help` and `--help` should match subcommands under that name rather than `"main"`.
#[rstest]
#[case::help_command("help my_command")]
#[case::help_flag("my_command --help")]
fn help_module_main_lists_qualified_subcommands(#[case] help: &str) -> Result {
    let outcome: String = test().run(format!(
        r#"
        def "main unrelated" [] {{}}
        module my_command {{
            export def main [] {{ "wow" }}
            export def two [] {{ "two" }}
            export alias t = two
        }}
        use my_command
        alias mt = my_command two
        {help} | ansi strip
        "#
    ))?;
    assert_contains("Usage:\n  > my_command", &outcome);
    assert_contains("my_command two (custom)", &outcome);
    assert_contains("mt (alias) - Alias for `my_command two`", &outcome);
    assert_contains("my_command t (alias) - Alias for `two`", &outcome);
    assert_contains_not("main unrelated", &outcome);
    Ok(())
}

#[rstest]
#[case::help_command("help my_command")]
#[case::help_flag("my_command --help")]
fn help_module_main_glob_import_uses_module_name(#[case] help: &str) -> Result {
    let outcome: String = test().run(format!(
        r#"
        module my_command {{
            export def main [] {{ "wow" }}
            export def two [] {{ "two" }}
            export def "main sub" [] {{ "sub" }}
            export def "my_command three" [] {{ "three" }}
        }}
        use my_command *
        {help} | ansi strip
        "#
    ))?;
    assert_contains("Usage:\n  > my_command", &outcome);
    assert_contains("my_command three (custom)", &outcome);
    assert_contains_not("main sub", &outcome);
    assert_contains_not("two (custom)", &outcome);
    Ok(())
}

#[test]
fn help_separates_multiple_module_mains_and_top_level_main() -> Result {
    let mut tester = test();
    let () = tester.run(
        r#"
        def main [] {}
        def "main top" [] {}
        module first {
            export def main [] {}
            export def one [] {}
        }
        module second {
            export def main [] {}
            export def two [] {}
        }
        use first
        use second
        "#,
    )?;

    let first_help: String = tester.run("first --help | ansi strip")?;
    assert_contains("first one (custom)", &first_help);
    assert_contains_not("second two", &first_help);
    assert_contains_not("main top", &first_help);

    let second_help: String = tester.run("second --help | ansi strip")?;
    assert_contains("second two (custom)", &second_help);
    assert_contains_not("first one", &second_help);
    assert_contains_not("main top", &second_help);

    let main_help: String = tester.run("main --help | ansi strip")?;
    assert_contains("main top (custom)", &main_help);
    assert_contains_not("first one", &main_help);
    assert_contains_not("second two", &main_help);
    Ok(())
}

#[rstest]
#[case::help_alias("help mc", "> my_command")]
#[case::help_aliases("help aliases mc", "> my_command")]
#[case::help_commands_alias("help commands mc", "> mc")]
#[case::alias_flag("mc --help", "> my_command")]
#[case::shadowed_parent("def my_command [] {}; help mc", "> my_command")]
#[case::shadowed_parent_flag("def my_command [] {}; mc --help", "> my_command")]
#[case::hidden_main_flag("hide my_command main; mc --help", "> my_command")]
fn help_alias_of_module_main_uses_module_name(
    #[case] help: &str,
    #[case] expected_usage: &str,
) -> Result {
    let outcome: String = test().run(format!(
        r#"
        module my_command {{
            export def main [] {{ "wow" }}
            export def two [] {{ "two" }}
        }}
        use my_command
        alias mc = my_command
        {help} | ansi strip
        "#
    ))?;
    assert_contains(expected_usage, &outcome);
    assert_contains_not("> main", &outcome);
    assert_contains("my_command two (custom)", &outcome);
    Ok(())
}

#[rstest]
#[case::help_command("help m start", "> m")]
#[case::help_aliases("help aliases m start", "> m")]
#[case::help_commands("help commands m start", "> m start")]
#[case::help_flag("m start --help", "> m")]
fn help_module_internal_alias_of_main_uses_module_name(
    #[case] help: &str,
    #[case] expected_usage: &str,
) -> Result {
    let outcome: String = test().run(format!(
        "
        module m {{
            export def main [] {{}}
            export def sub [] {{}}
            export alias start = main
        }}
        use m
        {help} | ansi strip
        "
    ))?;
    assert_contains(expected_usage, &outcome);
    assert_contains_not("> main", &outcome);
    assert_contains("m sub (custom)", &outcome);
    Ok(())
}

#[test]
fn help_saved_alias_does_not_leak_shadowed_module_main_subcommands() -> Result {
    let mut tester = test();
    let () = tester.run(
        r#"
        module my_command {
            export def main [] { "first" }
            export def from_first [] {}
            export def child [] { "first" }
        }
        use my_command
        alias saved = my_command
        alias old_child = my_command child
        module my_command {
            export def main [] { "second" }
            export def from_second [] {}
            export def child [] { "second" }
        }
        use my_command
        "#,
    )?;

    let saved_help: String = tester.run("help saved | ansi strip")?;
    assert_contains("my_command from_first (custom)", &saved_help);
    assert_contains("old_child (alias)", &saved_help);
    assert_contains_not("my_command from_second", &saved_help);

    let replacement_help: String = tester.run("help my_command | ansi strip")?;
    assert_contains("my_command from_second (custom)", &replacement_help);
    assert_contains("my_command child (custom)", &replacement_help);
    assert_contains_not("old_child (alias)", &replacement_help);
    Ok(())
}

#[test]
fn help_module_main_does_not_list_uninvocable_reexported_subcommand() -> Result {
    let outcome: String = test().run(
        r#"
        module m {
            export def main [] {}
            export def "m sub" [] {}
        }
        module outer { export use m * }
        use outer
        use m main
        help m | ansi strip
        "#,
    )?;
    assert_contains("Usage:\n  > m", &outcome);
    assert_contains_not("m sub (custom)", &outcome);
    Ok(())
}

#[rstest]
#[case::help_command("help outer inner")]
#[case::help_flag("outer inner --help")]
fn help_reexported_module_main_uses_qualified_name(#[case] help: &str) -> Result {
    let outcome: String = test().run(format!(
        "
        module inner {{
            export def main [x: int] {{ $x }}
            export def sub [] {{}}
        }}
        module outer {{
            export use inner
        }}
        use outer
        {help} | ansi strip
        "
    ))?;
    assert_contains("Usage:\n  > outer inner <x>", &outcome);
    assert_contains("outer inner sub (custom)", &outcome);
    Ok(())
}

#[rstest]
#[case::help_command("help outer git")]
#[case::help_externs("help externs outer git")]
fn help_reexported_extern_main_uses_qualified_name(#[case] help: &str) -> Result {
    let outcome: String = test().run(format!(
        "
        module git {{
            export extern main []
            export extern push []
        }}
        module outer {{
            export use git
        }}
        use outer
        {help} | ansi strip
        "
    ))?;
    assert_contains("Usage:\n  > outer git", &outcome);
    assert_contains("outer git push", &outcome);
    Ok(())
}

#[test]
fn help_inline_mod_merged_main_uses_parent_module_name() -> Result {
    let outcome: String = test().run(
        r#"
        module parent {
            export module mod {
                export def main [] { "merged" }
                export def sub [] { "sub" }
            }
        }
        use parent
        alias p = parent
        help aliases p | ansi strip
        "#,
    )?;
    assert_contains("Usage:\n  > parent", &outcome);
    assert_contains("parent sub (custom)", &outcome);
    assert_contains_not("> mod", &outcome);
    Ok(())
}

#[test]
fn help_directory_module_main_uses_directory_name(playground: Playground) -> Result {
    playground.dir("my_dir")?;
    playground.file(
        "my_dir/mod.nu",
        r#"
            export def main [] { "dir" }
            export def sub [] { "sub" }
        "#,
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use my_dir; alias md = my_dir")?;

    let direct: String = tester.run("my_dir --help | ansi strip")?;
    assert_contains("Usage:\n  > my_dir", &direct);
    assert_contains("my_dir sub (custom)", &direct);

    let via_alias: String = tester.run("help aliases md | ansi strip")?;
    assert_contains("Usage:\n  > my_dir", &via_alias);
    assert_contains("my_dir sub (custom)", &via_alias);
    assert_contains_not("> mod", &via_alias);
    Ok(())
}

#[test]
fn help_reexported_module_local_alias_to_main_uses_in_scope_name() -> Result {
    let mut tester = test();
    let () = tester.run(
        r#"
            module m {
                export def main [] { "main" }
                export def sub [] { "sub" }
                export alias start = main
            }
            module outer { export use m }
            use outer
        "#,
    )?;

    for cmd in [
        "help outer m start | ansi strip",
        "help aliases outer m start | ansi strip",
        "help commands outer m start | ansi strip",
        "outer m start --help | ansi strip",
    ] {
        let out: String = tester.run(cmd)?;
        assert_contains("Usage:\n  > outer m", &out);
        assert_contains("outer m sub (custom)", &out);
        assert_contains("outer m start (alias)", &out);
        assert_contains_not("Usage:\n  > m\n", &out);
        assert_contains_not("Usage:\n  > main", &out);
    }
    Ok(())
}
