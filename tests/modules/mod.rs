use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn module_hide_private_decl(playground: Playground) -> Result {
    for private_first in [true, false] {
        for (body, expected) in [
            // #5985: hide the private command directly or in a nested block.
            ("hide length; [1 2] | length", 2),
            ("do { hide length; [1 2] | length }", 2),
            // #5985: without hide, the private command shadows the builtin.
            ("[1 2] | length", 99),
        ] {
            let private = "def length [] { 99 }";
            let caller = format!("export def caller [] {{ {body} }}");
            let defs = if private_first {
                format!("{private}\n{caller}")
            } else {
                format!("{caller}\n{private}")
            };
            playground.file(
                "top.nu",
                format!("{defs}\nexport def other [] {{ [1 2] | length }}"),
            )?;
            let mut tester = test().cwd(playground.path());
            let () = tester.run("use top.nu")?;
            tester.run("top caller").expect_value_eq(expected)?;
            // #5985: hiding in caller must not affect another exported command.
            tester.run("top other").expect_value_eq(99)?;
        }
    }
    Ok(())
}

#[test]
fn module_private_import_decl(playground: Playground) -> Result {
    playground.file(
        "main.nu",
        indoc::indoc! {"
            use spam.nu foo-helper

            export def foo [] { foo-helper }
        "},
    )?;
    playground.file(
        "spam.nu",
        indoc::indoc! {r#"
            def get-foo [] { "foo" }
            export def foo-helper [] { get-foo }
        "#},
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use main.nu foo")?;
    tester.run("foo").expect_value_eq("foo")
}

#[test]
fn module_private_import_alias(playground: Playground) -> Result {
    playground.file(
        "main.nu",
        indoc::indoc! {"
            use spam.nu foo-helper

            export def foo [] { foo-helper }
        "},
    )?;
    playground.file(
        "spam.nu",
        indoc::indoc! {r#"
            export alias foo-helper = echo "foo"
        "#},
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use main.nu foo")?;
    tester.run("foo").expect_value_eq("foo")
}

#[test]
fn module_private_import_decl_not_public(playground: Playground) -> Result {
    playground.file("main.nu", "use spam.nu foo-helper")?;
    playground.file(
        "spam.nu",
        indoc::indoc! {r#"
            def get-foo [] { "foo" }
            export def foo-helper [] { get-foo }
        "#},
    )?;

    test()
        .cwd(playground.path())
        .run("use main.nu foo")
        .expect_error_code_eq("nu::parser::export_not_found")
}

#[test]
fn module_public_import_decl(playground: Playground) -> Result {
    playground.file("main.nu", "export use spam.nu foo")?;
    playground.file(
        "spam.nu",
        indoc::indoc! {r#"
            def foo-helper [] { "foo" }
            export def foo [] { foo-helper }
        "#},
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use main.nu foo")?;
    tester.run("foo").expect_value_eq("foo")
}

#[test]
fn module_public_import_alias(playground: Playground) -> Result {
    playground.file("main.nu", "export use spam.nu foo")?;
    playground.file(
        "spam.nu",
        indoc::indoc! {r#"
            export alias foo = echo "foo"
        "#},
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use main.nu foo")?;
    tester.run("foo").expect_value_eq("foo")
}

#[test]
fn module_public_import_decl_with_stored_where_condition(playground: Playground) -> Result {
    playground.file("main.nu", "export use mod.nu helper")?;

    playground.file(
        "mod.nu",
        indoc::indoc! {r#"
            export def helper [] {
                let cond = {|x| true }
                [{a: 1}] | where $cond
            }
            
            export def main [] { "ok" }
        "#},
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use main.nu helper")?;
    tester
        .run("helper | to nuon --raw")
        .expect_value_eq("[[a];[1]]")
}

#[test]
fn module_nested_imports(playground: Playground) -> Result {
    playground.file("main.nu", "export use spam.nu [ foo bar ]")?;
    playground.file("spam.nu", "export use spam2.nu [ foo bar ]")?;
    playground.file("spam2.nu", "export use spam3.nu [ foo bar ]")?;
    playground.file(
        "spam3.nu",
        indoc::indoc! {r#"
            export def foo [] { "foo" }
            export alias bar = echo "bar"
        "#},
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use main.nu foo")?;
    tester.run("foo").expect_value_eq("foo")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use main.nu bar")?;
    tester.run("bar").expect_value_eq("bar")
}

// Check the command output and the number of deprecation warnings (#11801).
fn check_module_scope(
    playground: &Playground,
    code: &str,
    expected: &str,
    warning: Option<&str>,
) -> Result {
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run(format!("nu -n --no-history -c '{code}' | complete"))?;
    assert_eq!(result.stdout.trim(), expected, "{}", result.stderr);
    if let Some(name) = warning {
        assert_contains(name, &result.stderr);
        assert_eq!(
            result.stderr.matches(" deprecated.").count(),
            1,
            "{}",
            result.stderr
        );
    } else {
        assert_eq!(result.stderr, "");
    }
    Ok(())
}

// Nested imports still search the script's library directories (#11801).
#[test]
fn module_file_scope_lib_dirs(playground: Playground) -> Result {
    playground.dir("lib1")?;
    playground.dir("lib2")?;
    playground.file("lib1/a.nu", "use b.nu; export def go [] { b hi }")?;
    playground.file("lib2/b.nu", "export def hi [] { 'hi from b' }")?;
    playground.file("script.nu", "const NU_LIB_DIRS = [(path self | path dirname | path join lib1) (path self | path dirname | path join lib2)]; use a.nu; a go")?;
    test()
        .cwd(playground.path())
        .run("source script.nu")
        .expect_value_eq("hi from b")
}

// Hiding the session overlay must not hide module-local commands (#11801).
#[test]
fn module_file_scope_overlay(playground: Playground) -> Result {
    playground.file("spam.nu", "export def x [] {}")?;
    playground.file(
        "hider.nu",
        "def helper [] { 'helper' }; export def go [] { overlay hide spam; helper }",
    )?;
    let mut tester = test().cwd(playground.path());
    let () = tester.run("overlay use spam.nu")?;
    tester
        .run("use hider.nu; hider go")
        .expect_value_eq("helper")?;
    test()
        .cwd(playground.path())
        .run("overlay use spam.nu; use hider.nu; hider go")
        .expect_value_eq("helper")
}

// An unclosed module block must not hide the importer's constants (#11801).
#[test]
fn module_file_scope_unclosed(playground: Playground) -> Result {
    playground.file("broken.nu", "export def f [] { do {|| 1 }")?;
    playground.file("importer.nu", "const k = 1; use broken.nu; $k")?;
    let output = std::process::Command::new(assert_cmd::cargo_bin!())
        .current_dir(playground.path())
        .args(["-n", "--no-history", "--ide-check", "100", "importer.nu"])
        .output()?;
    let diagnostics = String::from_utf8_lossy(&output.stdout);
    assert!(diagnostics.contains("Unclosed delimiter."), "{diagnostics}");
    assert!(
        !diagnostics.contains("Variable not found."),
        "{diagnostics}"
    );
    Ok(())
}

// The fallback crosses nested files but warns only once per name (#11801).
#[test]
#[deps(NU)]
fn module_file_scope_nested(playground: Playground) -> Result {
    playground.file("a.nu", "use b.nu probe; export def outer11801 [] { probe }")?;
    playground.file("b.nu", "export def probe [] { helper; helper }")?;
    check_module_scope(
        &playground,
        "def helper [] { 77 }; use a.nu outer11801; outer11801",
        "77",
        Some("helper"),
    )
}

#[test]
#[deps(NU)]
fn module_file_scope_short_local(playground: Playground) -> Result {
    playground.file(
        "parent.nu",
        r#"def "helper sub" [] { "importer" }; use child.nu other"#,
    )?;
    playground.file(
        "child.nu",
        r#"def helper [x] { $"own ($x)" }; alias h = helper; export def other [] {}; export def probe [] { $"(helper sub), (h sub)" }"#,
    )?;
    for imports in [
        "use child.nu probe; use parent.nu",
        "use parent.nu; use child.nu probe",
    ] {
        check_module_scope(
            &playground,
            &format!("{imports}; probe"),
            "own sub, own sub",
            None,
        )?;
    }
    Ok(())
}

#[test]
#[deps(NU)]
fn module_file_scope_short_builtin(playground: Playground) -> Result {
    playground.file("child.nu", "export def probe [] { str foo }")?;
    check_module_scope(
        &playground,
        r#"def "str foo" [] { 42 }; use child.nu probe; probe"#,
        "42",
        Some("str foo"),
    )
}

#[test]
#[deps(NU)]
fn module_file_scope_completers(playground: Playground) -> Result {
    let defs =
        "export def arg [x: string@comp] { $x }; @complete comp\nexport def probe [] { arg ok }";
    playground.file("child.nu", defs)?;
    playground.file("local.nu", format!("def comp [] {{ [] }}; {defs}"))?;
    for (file, warning) in [("child", Some("comp")), ("local", None)] {
        check_module_scope(
            &playground,
            &format!("def comp [] {{ [] }}; use {file}.nu probe; probe"),
            "ok",
            warning,
        )?;
    }
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n --no-history -c 'use child.nu' | complete")?;
    assert_contains("nu::parser::unknown_command", &result.stderr);
    Ok(())
}

// Importer constants also warn (#11801).
#[test]
#[deps(NU)]
fn module_file_scope_constant(playground: Playground) -> Result {
    playground.file("mod.nu", "export def probe [] { $x11801 }")?;
    check_module_scope(
        &playground,
        "const x11801 = 77; use mod.nu probe; probe",
        "77",
        Some("$x11801"),
    )
}

// A file imported through a different module must still resolve the same built-in (#11801).
#[rstest]
#[case::different_arity("use child.nu other; export def merge [a b c] { 0 }")]
#[case::predeclared("use child.nu other; export def merge [a] { {score: 0} }")]
#[case::declared("export def merge [a] { {score: 0} }; use child.nu other")]
fn module_file_scope_import_order(
    #[case] parent: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file("parent.nu", parent)?;
    playground.file(
        "child.nu",
        indoc::indoc! {"
            export def other [] {}
            export def score [] { {x: 1} | merge {score: 42} | get score }
        "},
    )?;

    for imports in [
        "use child.nu score; use parent.nu",
        "use parent.nu; use child.nu score",
    ] {
        test()
            .cwd(playground.path())
            .run(format!("{imports}; score"))
            .expect_value_eq(42)?;
    }
    Ok(())
}

#[test]
fn module_file_scope_forward_reference(playground: Playground) -> Result {
    playground.file(
        "parent.nu",
        indoc::indoc! {"
            module inner { export def local [] { helper } }
            export use inner local
            def helper [] { 42 }
        "},
    )?;
    test()
        .cwd(playground.path())
        .run("use parent.nu; parent local")
        .expect_value_eq(42)
}

#[test]
fn module_file_scope_std_rfc_submodule() -> Result {
    // #15438: The caller's path module must not shadow std-rfc's own submodule.
    let mut tester = test();
    let () = tester.run("module path { export def foo [] {} }; use path; use std-rfc")?;
    tester
        .run("'a.txt' | std-rfc with-extension md")
        .expect_value_eq("a.md")?;
    tester
        .run("scope modules | where name == 'std-rfc' | get commands.0.name | 'foo' in $in")
        .expect_value_eq(false)
}

#[test]
fn module_nested_imports_in_dirs(playground: Playground) -> Result {
    playground.file("main.nu", "export use spam/spam.nu [ foo bar ]")?;
    playground.at("spam", |spam| {
        spam.file("spam.nu", "export use spam2/spam2.nu [ foo bar ]")?;
        spam.file("spam2/spam2.nu", "export use ../spam3/spam3.nu [ foo bar ]")?;
        spam.file(
            "spam3/spam3.nu",
            indoc::indoc! {r#"
                export def foo [] { "foo" }
                export alias bar = echo "bar"
            "#},
        )
    })?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use main.nu foo")?;
    tester.run("foo").expect_value_eq("foo")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use main.nu bar")?;
    tester.run("bar").expect_value_eq("bar")
}

#[test]
fn module_public_import_decl_prefixed(playground: Playground) -> Result {
    playground.file("main.nu", "export use spam.nu")?;
    playground.file(
        "spam.nu",
        indoc::indoc! {r#"
            def foo-helper [] { "foo" }
            export def foo [] { foo-helper }
        "#},
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use main.nu")?;
    tester.run("main spam foo").expect_value_eq("foo")
}

#[test]
fn module_nested_imports_in_dirs_prefixed(playground: Playground) -> Result {
    playground.file(
        "main.nu",
        r#"export use spam/spam.nu [ "spam2 foo" "spam2 spam3 bar" ]"#,
    )?;
    playground.at("spam", |spam| {
        spam.file("spam.nu", "export use spam2/spam2.nu")?;
        spam.file(
            "spam2/spam2.nu",
            indoc::indoc! {"
                export use ../spam3/spam3.nu
                export use ../spam3/spam3.nu foo
            "},
        )?;
        spam.file(
            "spam3/spam3.nu",
            indoc::indoc! {r#"
                export def foo [] { "foo" }
                export alias bar = echo "bar"
            "#},
        )
    })?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use main.nu")?;
    tester.run("main spam2 foo").expect_value_eq("foo")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run(r#"use main.nu "spam2 spam3 bar""#)?;
    tester.run("spam2 spam3 bar").expect_value_eq("bar")
}

#[test]
fn module_import_env_1(playground: Playground) -> Result {
    playground.file(
        "main.nu",
        indoc::indoc! {"
            export-env { source-env spam.nu }

            export def foo [] { $env.FOO_HELPER }
        "},
    )?;
    playground.file(
        "spam.nu",
        indoc::indoc! {r#"
            export-env { $env.FOO_HELPER = "foo" }
        "#},
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("source-env main.nu")?;
    let () = tester.run("use main.nu foo")?;
    tester.run("foo").expect_value_eq("foo")
}

#[test]
fn module_import_env_2(playground: Playground) -> Result {
    playground.file("main.nu", "export-env { source-env spam.nu }")?;
    playground.file("spam.nu", r#"export-env { $env.FOO = "foo" }"#)?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("source-env main.nu")?;
    tester.run("$env.FOO").expect_value_eq("foo")
}

#[test]
fn module_cyclical_imports_0(playground: Playground) -> Result {
    playground.file("spam.nu", "use eggs.nu")?;

    test()
        .cwd(playground.path())
        .run("module eggs { use spam.nu }")
        .expect_error_code_eq("nu::parser::module_not_found")
}

#[test]
fn module_cyclical_imports_1(playground: Playground) -> Result {
    playground.file("spam.nu", "use spam.nu")?;

    test()
        .cwd(playground.path())
        .run("use spam.nu")
        .expect_error_code_eq("nu::parser::circular_import")
}

#[test]
fn module_cyclical_imports_2(playground: Playground) -> Result {
    playground.file("spam.nu", "use eggs.nu")?;
    playground.file("eggs.nu", "use spam.nu")?;

    test()
        .cwd(playground.path())
        .run("use spam.nu")
        .expect_error_code_eq("nu::parser::circular_import")
}

#[test]
fn module_cyclical_imports_3(playground: Playground) -> Result {
    playground.file("spam.nu", "use eggs.nu")?;
    playground.file("eggs.nu", "use bacon.nu")?;
    playground.file("bacon.nu", "use spam.nu")?;

    test()
        .cwd(playground.path())
        .run("use spam.nu")
        .expect_error_code_eq("nu::parser::circular_import")
}

#[test]
fn module_import_const_file(playground: Playground) -> Result {
    playground.file("spam.nu", r#"export def foo [] { "foo" }"#)?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("const file = 'spam.nu'")?;
    let () = tester.run("use $file foo")?;
    tester.run("foo").expect_value_eq("foo")
}

#[test]
fn module_import_const_module_name(playground: Playground) -> Result {
    playground.file("spam.nu", r#"export def foo [] { "foo" }"#)?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run(r#"module spam { export def foo [] { "foo" } }"#)?;
    let () = tester.run("const mod = 'spam'")?;
    let () = tester.run("use $mod foo")?;
    tester.run("foo").expect_value_eq("foo")
}

#[test]
fn module_valid_def_name() -> Result {
    test()
        .run(r#"module spam { def spam [] { "spam" } }"#)
        .expect_value_eq(())
}

#[test]
fn module_invalid_def_name() -> Result {
    test()
        .run(r#"module spam { export def spam [] { "spam" } }"#)
        .expect_error_code_eq("nu::parser::named_as_module")
}

#[test]
fn module_valid_alias_name_1() -> Result {
    test()
        .run(r#"module spam { alias spam = echo "spam" }"#)
        .expect_value_eq(())
}

#[test]
fn module_valid_alias_name_2() -> Result {
    test()
        .run(r#"module spam { alias main = echo "spam" }"#)
        .expect_value_eq(())
}

#[test]
fn module_invalid_alias_name() -> Result {
    test()
        .run(r#"module spam { export alias spam = echo "spam" }"#)
        .expect_error_code_eq("nu::parser::named_as_module")
}

#[test]
fn module_main_alias_not_allowed() -> Result {
    test()
        .run("module spam { export alias main = echo 'spam' }")
        .expect_error_code_eq("nu::parser::export_main_alias_not_allowed")
}

#[test]
fn module_valid_known_external_name() -> Result {
    test()
        .run("module spam { extern spam [] }")
        .expect_value_eq(())
}

#[test]
fn module_invalid_known_external_name() -> Result {
    test()
        .run("module spam { export extern spam [] }")
        .expect_error_code_eq("nu::parser::named_as_module")
}

#[test]
fn main_inside_module_is_main() -> Result {
    let mut tester = test();
    let () = tester.run(
        "
        module spam {
            export def main [] { 'foo' };
            export def foo [] { main }
        }
        ",
    )?;
    let () = tester.run("use spam foo")?;
    tester.run("foo").expect_value_eq("foo")
}

#[test]
fn module_as_file() -> Result {
    let mut tester = test().cwd("tests/modules");
    let () = tester.run("module samples/spam.nu")?;
    let () = tester.run("use spam foo")?;
    tester.run("foo").expect_value_eq("foo")
}

#[test]
fn export_module_as_file() -> Result {
    let mut tester = test().cwd("tests/modules");
    let () = tester.run("export module samples/spam.nu")?;
    let () = tester.run("use spam foo")?;
    tester.run("foo").expect_value_eq("foo")
}

#[test]
fn deep_import_patterns() -> Result {
    let module_decl = "
        module spam {
            export module eggs {
                export module beans {
                    export def foo [] { 'foo' };
                    export def bar [] { 'bar' }
                }; export use beans
            }; export use eggs
        }
    ";

    let mut tester = test();
    let () = tester.run(module_decl)?;
    let () = tester.run("use spam")?;
    tester.run("spam eggs beans foo").expect_value_eq("foo")?;

    let mut tester = test();
    let () = tester.run(module_decl)?;
    let () = tester.run("use spam eggs")?;
    tester.run("eggs beans foo").expect_value_eq("foo")?;

    let mut tester = test();
    let () = tester.run(module_decl)?;
    let () = tester.run("use spam eggs beans")?;
    tester.run("beans foo").expect_value_eq("foo")?;

    let mut tester = test();
    let () = tester.run(module_decl)?;
    let () = tester.run("use spam eggs beans foo")?;
    tester.run("foo").expect_value_eq("foo")
}

#[rstest]
fn deep_import_aliased_external_args(
    #[values(
        "use spam; spam eggs beans foo bar",
        "use spam eggs; eggs beans foo bar",
        "use spam eggs beans; beans foo bar",
        "use spam eggs beans foo; foo bar"
    )]
    input: &str,
) -> Result {
    let module_decl = "
        module spam {
            export module eggs {
                export module beans {
                    export alias foo = ^echo
                }; export use beans
            }; export use eggs
        }
    ";
    let mut tester = test().inherit_path();
    let () = tester.run(module_decl)?;
    tester.run(input).expect_value_eq("bar")
}

#[rstest]
#[case("spam", "spam")]
#[case("spam foo", "foo")]
#[case("spam bar", "bar")]
#[case("spam foo baz", "foobaz")]
#[case("spam bar baz", "barbaz")]
#[case("spam baz", "spambaz")]
#[case::deep("spam bacon", "bacon")]
#[case::deep("spam bacon foo", "bacon foo")]
#[case::deep("spam bacon beans", "beans")]
#[case::deep("spam bacon beans foo", "beans foo")]
fn module_dir(#[case] code: &str, #[case] expected: impl IntoValue) -> Result {
    let mut tester = test().cwd("tests/modules");
    let () = tester.run("use samples/spam")?;
    tester.run(code).expect_value_eq(expected)
}

#[test]
fn module_dir_import_twice_no_panic() -> Result {
    let import = "use samples/spam";
    let mut tester = test().cwd("tests/modules");
    let () = tester.run(import)?;
    let () = tester.run(import)?;
    tester.run("spam").expect_value_eq("spam")
}

#[test]
fn module_dir_missing_mod_nu() -> Result {
    test()
        .cwd("tests/modules")
        .run("use samples/missing_mod_nu")
        .expect_error_code_eq("nu::parser::module_missing_mod_nu_file")
}

#[test]
fn module_dir_circular_import_through_parent_dir(playground: Playground) -> Result {
    playground.file("spam/mod.nu", "export module spam2")?;
    playground.file("spam/spam2/mod.nu", "use ../mod.nu")?;

    test()
        .cwd(playground.path())
        .run("use spam")
        .expect_error_code_eq("nu::parser::circular_import")
}

/// Standard library paths like `std/log/mod.nu` are virtual, so a real file at the same
/// relative path under the directory nu was started in is a different file.
#[test]
#[deps(NU)]
fn module_wrapping_std_module_of_same_path_is_not_circular(playground: Playground) -> Result {
    playground.file("std/log/mod.nu", "export use std/log *")?;

    // The child nu is started in the playground, where `std/log/mod.nu` is a real file.
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run(r#"nu -n -c "use ./std/log; 'imported'" | complete"#)?;

    assert_eq!(result.stdout.trim(), "imported", "{result:?}");
    Ok(())
}

#[test]
fn module_dir_name_keeps_dots(playground: Playground) -> Result {
    playground.dir("spam.eggs")?;
    playground.file("spam.eggs/mod.nu", r#"export def foo [] { "foo" }"#)?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.eggs")?;
    tester.run("spam.eggs foo").expect_value_eq("foo")?;
    tester
        .run("scope modules | where name == 'spam.eggs' | length")
        .expect_value_eq(1)
}

#[test]
fn allowed_local_module() -> Result {
    test()
        .run("module spam { module spam {} }")
        .expect_value_eq(())
}

#[test]
fn not_allowed_submodule() -> Result {
    test()
        .run("module spam { export module spam {} }")
        .expect_error_code_eq("nu::parser::named_as_module")
}

#[test]
fn module_self_name() -> Result {
    let mut tester = test();
    let () = tester.run("module spam { export module mod { export def main [] { 'spam' } } }")?;
    let () = tester.run("use spam")?;
    tester.run("spam").expect_value_eq("spam")
}

#[test]
fn module_self_name_main_not_allowed() -> Result {
    test()
        .run(
            "
            module spam {
                export def main [] { 'main spam' };

                export module mod {
                    export def main [] { 'mod spam' }
                }
            }
            ",
        )
        .expect_error_code_eq("nu::parser::module_double_main")?;

    test()
        .run(
            "
            module spam {
                export module mod {
                    export def main [] { 'mod spam' }
                };

                export def main [] { 'main spam' }
            }
            ",
        )
        .expect_error_code_eq("nu::parser::module_double_main")
}

#[test]
fn module_main_not_found() -> Result {
    let mut tester = test();
    let () = tester.run("module spam {}")?;
    tester
        .run("use spam main")
        .expect_error_code_eq("nu::parser::export_not_found")?;

    let mut tester = test();
    let () = tester.run("module spam {}")?;
    tester
        .run("use spam [ main ]")
        .expect_error_code_eq("nu::parser::export_not_found")
}

#[test]
fn nested_list_export_works() -> Result {
    let module = "
        module spam {
            export module eggs {
                export def bacon [] { 'bacon' }
            }

            export def sausage [] { 'sausage' }
        }
    ";

    let mut tester = test();
    let () = tester.run(module)?;
    let () = tester.run("use spam [sausage eggs]")?;
    tester.run("eggs bacon").expect_value_eq("bacon")
}

#[rstest]
#[case(
    &[
        "use voice.nu",
        r#""export def cat [] { 'woem' }" | save -f animals.nu"#,
        "use voice.nu",
    ],
    "voice animals cat",
    "woem"
)]
#[case(
    &[
        "use voice.nu",
        r#""export def cat [] { 'meow' }" | save -f animals.nu"#,
        // should also verify something unchanged if `use voice`.
        "use voice",
    ],
    "voice animals cat",
    "meow"
)]
#[case(
    &[
        "use voice.nu animals cat",
        r#""export def cat [] { 'woem' }" | save -f animals.nu"#,
        "use voice.nu animals cat",
    ],
    "cat",
    "woem"
)]
fn reload_submodules(
    #[case] setup: &[&str],
    #[case] code: &str,
    #[case] expected: impl IntoValue,
    #[ignore] playground: Playground,
) -> Result {
    playground.file("voice.nu", "export module animals.nu; export use animals")?;
    playground.file("animals.nu", "export def cat [] { 'meow' }")?;

    let mut tester = test().cwd(playground.path());
    for line in setup {
        let () = tester.run(line)?;
    }
    tester.run(code).expect_value_eq(expected)
}

#[test]
fn use_submodules(playground: Playground) -> Result {
    playground.file("voice.nu", "export use animals.nu")?;
    playground.file("animals.nu", "export def cat [] { 'meow' }")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use voice.nu")?;
    let () = tester.run(r#""export def cat [] { 'woem' }" | save -f animals.nu"#)?;
    let () = tester.run("use voice.nu")?;
    tester
        .run("(voice animals cat) == 'woem'")
        .expect_value_eq(true)?;

    // `use voice` by name picks up the change too.
    let mut tester = test().cwd(playground.path());
    let () = tester.run("use voice.nu")?;
    let () = tester.run(r#""export def cat [] { 'meow' }" | save -f animals.nu"#)?;
    let () = tester.run("use voice")?;
    tester
        .run("(voice animals cat) == 'meow'")
        .expect_value_eq(true)?;

    // also verify something is changed when using members.
    playground.file("voice.nu", "export use animals.nu cat")?;
    playground.file("animals.nu", "export def cat [] { 'meow' }")?;
    let mut tester = test().cwd(playground.path());
    let () = tester.run("use voice.nu")?;
    let () = tester.run(r#""export def cat [] { 'woem' }" | save -f animals.nu"#)?;
    let () = tester.run("use voice.nu")?;
    tester.run("(voice cat) == 'woem'").expect_value_eq(true)?;

    playground.file("voice.nu", "export use animals.nu *")?;
    playground.file("animals.nu", "export def cat [] { 'meow' }")?;
    let mut tester = test().cwd(playground.path());
    let () = tester.run("use voice.nu")?;
    let () = tester.run(r#""export def cat [] { 'woem' }" | save -f animals.nu"#)?;
    let () = tester.run("use voice.nu")?;
    tester.run("(voice cat) == 'woem'").expect_value_eq(true)?;

    playground.file("voice.nu", "export use animals.nu [cat]")?;
    playground.file("animals.nu", "export def cat [] { 'meow' }")?;
    let mut tester = test().cwd(playground.path());
    let () = tester.run("use voice.nu")?;
    let () = tester.run(r#""export def cat [] { 'woem' }" | save -f animals.nu"#)?;
    let () = tester.run("use voice.nu")?;
    tester.run("(voice cat) == 'woem'").expect_value_eq(true)
}

#[rstest]
// `shared.nu` is reached through both `a.nu` and `b.nu`: changing it must reload both.
#[case(r#""export def s [] { 'woem' }" | save -f shared.nu"#, ["woem", "woem"])]
// The walk finds `a.nu` and `shared.nu` unchanged first; marking them as seen must not stop it
// from going on to find the change in `b.nu`.
#[case(r#""use shared.nu; export def y [] { 'woem' }" | save -f b.nu"#, ["meow", "woem"])]
fn reload_module_reached_through_several_imports(
    #[case] change: &str,
    #[case] expected: [&str; 2],
    #[ignore] playground: Playground,
) -> Result {
    playground.file("lib.nu", "export use a.nu; export use b.nu")?;
    playground.file("a.nu", "use shared.nu; export def x [] { shared s }")?;
    playground.file("b.nu", "use shared.nu; export def y [] { shared s }")?;
    playground.file("shared.nu", "export def s [] { 'meow' }")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use lib.nu")?;
    let () = tester.run(change)?;
    let () = tester.run("use lib.nu")?;
    tester
        .run("[(lib a x) (lib b y)]")
        .expect_value_eq(expected.to_vec())
}

#[test]
fn use_nested_submodules(playground: Playground) -> Result {
    playground.file("voice.nu", "export use animals.nu")?;
    playground.file("animals.nu", "export use nested_animals.nu")?;
    playground.file("nested_animals.nu", "export def cat [] { 'meow' }")?;
    let mut tester = test().cwd(playground.path());
    let () = tester.run("use voice.nu")?;
    let () = tester.run(r#""export def cat [] { 'woem' }" | save -f nested_animals.nu"#)?;
    let () = tester.run("use voice.nu")?;
    tester
        .run("(voice animals nested_animals cat) == 'woem'")
        .expect_value_eq(true)?;

    playground.file("voice.nu", "export use animals.nu")?;
    playground.file("animals.nu", "export use nested_animals.nu cat")?;
    playground.file("nested_animals.nu", "export def cat [] { 'meow' }")?;
    let mut tester = test().cwd(playground.path());
    let () = tester.run("use voice.nu")?;
    let () = tester.run(r#""export def cat [] { 'woem' }" | save -f nested_animals.nu"#)?;
    let () = tester.run("use voice.nu")?;
    tester
        .run("(voice animals cat) == 'woem'")
        .expect_value_eq(true)?;

    playground.file("animals.nu", "export use nested_animals.nu cat")?;
    playground.file("nested_animals.nu", "export def cat [] { 'meow' }")?;
    let mut tester = test().cwd(playground.path());
    let () = tester.run("module voice { export module animals.nu }")?;
    let () = tester.run("use voice")?;
    let () = tester.run(r#""export def cat [] { 'woem' }" | save -f nested_animals.nu"#)?;
    let () = tester.run("use voice.nu")?;
    tester
        .run("(voice animals cat) == 'woem'")
        .expect_value_eq(true)
}

// A module imported inside a command body is still a dependency of the enclosing module
// (#13235).
#[test]
fn reload_module_used_inside_command_body(playground: Playground) -> Result {
    playground.file(
        "animals.nu",
        "export def main [] {\n    use nested_animals.nu cat\n    cat\n}",
    )?;
    playground.file("nested_animals.nu", "export def cat [] { 'meow' }")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use animals.nu")?;
    let () = tester.run(r#""export def cat [] { 'woem' }" | save -f nested_animals.nu"#)?;
    let () = tester.run("use animals.nu")?;
    tester.run("animals").expect_value_eq("woem")
}

// `use <name>` reads the module's file again once it has changed, like `use <path>` does.
#[rstest]
#[case::prefixed("use spam.nu", "use spam", "spam foo")]
#[case::glob("use spam.nu *", "use spam *", "foo")]
#[case::member("use spam.nu foo", "use spam foo", "foo")]
#[case::member_list("use spam.nu [foo]", "use spam [foo]", "foo")]
fn use_by_name_reads_a_changed_file(
    #[case] first: &str,
    #[case] again: &str,
    #[case] call: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file("spam.nu", "export def foo [] { 'old' }")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run(first)?;
    let () = tester.run(r#""export def foo [] { 'new' }" | save -f spam.nu"#)?;
    // Nothing changes until the next `use`.
    tester.run(call).expect_value_eq("old")?;
    let () = tester.run(again)?;
    tester.run(call).expect_value_eq("new")
}

#[rstest]
#[case::mod_nu("pkg/mod.nu")]
#[case::imported("pkg/sub.nu")]
fn use_by_name_reads_a_changed_directory_module(
    #[case] edited: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.dir("pkg")?;
    playground.file("pkg/mod.nu", "export use sub.nu *")?;
    playground.file("pkg/sub.nu", "export def foo [] { 'old' }")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use pkg")?;
    tester.run("pkg foo").expect_value_eq("old")?;
    let () = tester.run_with_data(format!("save -f {edited}"), "export def foo [] { 'new' }")?;
    let () = tester.run("use pkg")?;
    tester.run("pkg foo").expect_value_eq("new")
}

#[test]
fn use_by_name_runs_a_changed_export_env(playground: Playground) -> Result {
    playground.file("spam.nu", "export-env { $env.SPAM = 'old' }")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu")?;
    let () = tester.run(r#""export-env { $env.SPAM = 'new' }" | save -f spam.nu"#)?;
    let () = tester.run("use spam")?;
    tester.run("$env.SPAM").expect_value_eq("new")
}

// A module written at the prompt has no file to read, even if one with its name sits in the cwd.
#[test]
fn use_by_name_keeps_an_inline_module(playground: Playground) -> Result {
    playground.file("spam.nu", "export def foo [] { 'file' }")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("module spam { export def foo [] { 'inline' } }")?;
    let () = tester.run("use spam")?;
    tester.run("spam foo").expect_value_eq("inline")
}

#[test]
fn use_by_name_keeps_the_module_when_its_file_is_gone(playground: Playground) -> Result {
    playground.file("spam.nu", "export def foo [] { 'old' }")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu")?;
    std::fs::remove_file(playground.path().join("spam.nu"))?;
    let () = tester.run("use spam")?;
    tester.run("spam foo").expect_value_eq("old")
}

// Reloading drops what the new version no longer exports, however the module was imported.
#[rstest]
#[case::path_prefixed("use spam.nu", "use spam.nu", "spam bar", "spam foo")]
#[case::path_glob("use spam.nu *", "use spam.nu *", "bar", "foo")]
#[case::name_prefixed("use spam.nu", "use spam", "spam bar", "spam foo")]
#[case::name_glob("use spam.nu *", "use spam *", "bar", "foo")]
#[case::alias_prefixed("use spam.nu", "use spam.nu", "spam baz", "spam foo")]
#[case::alias_glob("use spam.nu *", "use spam.nu *", "baz", "foo")]
#[case::main_prefixed("use spam.nu", "use spam.nu", "spam", "spam foo")]
#[case::main_glob("use spam.nu *", "use spam.nu *", "spam", "foo")]
#[case::prefixed_then_glob("use spam.nu", "use spam.nu *", "spam bar", "foo")]
#[case::submodule("use spam.nu *", "use spam.nu *", "sub cmd", "foo")]
fn deleted_definition_goes_away_on_reload(
    #[case] first: &str,
    #[case] again: &str,
    #[case] deleted: &str,
    #[case] kept: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file(
        "spam.nu",
        "
            export module sub { export def cmd [] { 'cmd' } }
            export def main [] { 'main' }
            export def foo [] { 'old' }
            export def bar [] { 'bar' }
            export alias baz = echo 'baz'
            ",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run(first)?;
    let _: Value = tester.run(deleted)?;
    let () = tester.run(r#""export def foo [] { 'new' }" | save -f spam.nu"#)?;
    let () = tester.run(again)?;
    tester.run(kept).expect_value_eq("new")?;
    tester
        .run(deleted)
        .expect_error_code_eq("nu::shell::external_command")
}

#[test]
fn deleted_type_alias_goes_away_on_reload(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "export type Animal = string; export def foo [] { 'foo' }",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run("let a: Animal = 'cat'")?;
    let () = tester.run(r#""export def foo [] { 'foo' }" | save -f spam.nu"#)?;
    let () = tester.run("use spam.nu *")?;
    tester
        .run("let b: Animal = 'cat'")
        .expect_error_code_eq("nu::parser::unknown_type")
}

#[test]
fn deleted_declared_extern_goes_away_on_reload(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "export extern bat [--[no-]color]\nexport extern cat [--[no-]color]",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    // The commands whose declared externs completion reads.
    let declared = "[bat cat] | where {|c| ($'($c) --' | debug complete | get declared) != null } | str join ','";
    tester.run(declared).expect_value_eq("bat,cat")?;
    let () = tester.run(r#""export extern bat [--[no-]color]" | save -f spam.nu"#)?;
    let () = tester.run("use spam.nu *")?;
    tester.run(declared).expect_value_eq("bat")
}

#[test]
fn reload_keeps_a_command_redefined_since_the_import(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "export def foo [] { 'foo' }; export def bar [] { 'bar' }",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run("def bar [] { 'mine' }")?;
    let () = tester.run(r#""export def foo [] { 'foo' }" | save -f spam.nu"#)?;
    let () = tester.run("use spam.nu *")?;
    tester.run("bar").expect_value_eq("mine")
}

// Dropping a re-export doesn't undo importing the same command from its own module.
#[rstest]
#[case::direct("export use b.nu [foo bar]", "export use b.nu [foo]")]
#[case::through_another_module("export use c.nu [foo bar]", "export use c.nu [foo]")]
fn reload_keeps_a_command_imported_from_its_own_module(
    #[case] first: &str,
    #[case] edited: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file(
        "b.nu",
        "export def foo [] { 'foo' }; export def bar [] { 'bar' }",
    )?;
    playground.file("c.nu", "export use b.nu [foo bar]")?;
    playground.file("a.nu", first)?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use b.nu bar")?;
    let () = tester.run("use a.nu *")?;
    let () = tester.run_with_data("save -f a.nu", edited)?;
    let () = tester.run("use a *")?;
    tester.run("bar").expect_value_eq("bar")
}

#[test]
fn reload_hides_a_dropped_reexport_you_only_got_through_the_module(
    playground: Playground,
) -> Result {
    playground.file(
        "b.nu",
        "export def foo [] { 'foo' }; export def bar [] { 'bar' }",
    )?;
    playground.file("a.nu", "export use b.nu [foo bar]")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use a.nu *")?;
    let () = tester.run_with_data("save -f a.nu", "export use b.nu [foo]")?;
    let () = tester.run("use a *")?;
    tester.run("foo").expect_value_eq("foo")?;
    tester
        .run("bar")
        .expect_error_code_eq("nu::shell::external_command")
}

// `use a.nu *` binds `b` when `a` has `export use b.nu`. That doesn't count as importing from `b`.
#[test]
fn reload_hides_a_deleted_command_of_a_module_the_glob_bound(playground: Playground) -> Result {
    playground.file(
        "b.nu",
        "export def foo [] { 'foo' }; export def bar [] { 'bar' }",
    )?;
    playground.file("a.nu", "export use b.nu")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use a.nu *")?;
    let () = tester.run_with_data("save -f b.nu", "export def foo [] { 'new' }")?;
    let () = tester.run("use a *")?;
    tester.run("b foo").expect_value_eq("new")?;
    tester
        .run("b bar")
        .expect_error_code_eq("nu::shell::external_command")
}

// A reload moves every name still showing the old version, not only the ones this `use` named.
#[rstest]
#[case::bare_after_prefixed(
    &["use spam.nu *"],
    "use spam",
    "foo"
)]
#[case::member_after_another_member(
    &["use spam.nu foo", "use spam.nu bar"],
    "use spam foo",
    "bar"
)]
#[case::prefixed_after_member(
    &["use spam.nu"],
    "use spam foo",
    "spam bar"
)]
#[case::by_path(&["use spam.nu foo", "use spam.nu bar"], "use spam.nu foo", "bar")]
fn reload_moves_kept_names_to_the_new_version(
    #[case] first: &[&str],
    #[case] again: &str,
    #[case] call: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file(
        "spam.nu",
        "export def foo [] { 'old' }; export def bar [] { 'old' }",
    )?;

    let mut tester = test().cwd(playground.path());
    for command in first {
        let () = tester.run(*command)?;
    }
    let () = tester.run_with_data(
        "save -f spam.nu",
        "export def foo [] { 'new' }; export def bar [] { 'new' }",
    )?;
    let () = tester.run(again)?;
    tester.run(call).expect_value_eq("new")
}

#[test]
fn reload_moves_kept_constants_and_submodules_to_the_new_version(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "export const X = 'old'; export module sub { export def x [] { 'old' } }",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run_with_data(
        "save -f spam.nu",
        "export const X = 'new'; export module sub { export def x [] { 'new' } }",
    )?;
    let () = tester.run("use spam")?;
    tester.run("$X").expect_value_eq("new")?;
    let () = tester.run("use sub")?;
    tester.run("sub x").expect_value_eq("new")
}

#[rstest]
#[case::glob("use spam *")]
#[case::prefixed("use spam")]
#[case::by_path("use spam.nu *")]
fn deleted_constant_goes_away_on_reload(
    #[case] again: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file("spam.nu", "export const X = 'old'; export const Y = 'old'")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run_with_data("save -f spam.nu", "export const Y = 'new'")?;
    let () = tester.run(again)?;
    tester.run("$Y").expect_value_eq("new")?;
    tester
        .run("$X")
        .expect_error_code_eq("nu::parser::variable_not_found")
}

#[test]
fn reload_keeps_a_constant_redefined_since_the_import(playground: Playground) -> Result {
    playground.file("spam.nu", "export const X = 'old'; export const Y = 'old'")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run("const X = 'mine'")?;
    let () = tester.run_with_data("save -f spam.nu", "export const Y = 'new'")?;
    let () = tester.run("use spam *")?;
    tester.run("$X").expect_value_eq("mine")
}

#[test]
fn reload_keeps_a_constant_imported_from_its_own_module(playground: Playground) -> Result {
    playground.file("b.nu", "export const X = 'x'; export const Y = 'y'")?;
    playground.file("a.nu", "export use b.nu [X Y]")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use b.nu X")?;
    let () = tester.run("use a.nu *")?;
    let () = tester.run_with_data("save -f a.nu", "export use b.nu [Y]")?;
    let () = tester.run("use a *")?;
    tester.run("$X").expect_value_eq("x")
}

#[test]
fn reload_keeps_a_type_alias_imported_from_its_own_module(playground: Playground) -> Result {
    playground.file(
        "b.nu",
        "export type Animal = string; export type Size = int",
    )?;
    playground.file("a.nu", "export use b.nu [Animal Size]")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use b.nu Animal")?;
    let () = tester.run("use a.nu *")?;
    let () = tester.run_with_data("save -f a.nu", "export use b.nu [Size]")?;
    let () = tester.run("use a *")?;
    let () = tester.run("let a: Size = 1")?;
    let () = tester.run("let b: Animal = 'cat'")?;
    Ok(())
}

#[test]
fn reload_moves_a_kept_type_alias_to_the_new_version(playground: Playground) -> Result {
    playground.file("spam.nu", "export type Animal = string")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run_with_data("save -f spam.nu", "export type Animal = int")?;
    let () = tester.run("use spam")?;
    let () = tester.run("let a: Animal = 1")?;
    tester
        .run("let b: Animal = 'cat'")
        .expect_error_code_eq("nu::parser::type_mismatch")
}

const SPAM_WITH_SUBMODULE: &str =
    "export module sub { export def x [] { 'old' } }; export def foo [] { 'old' }";

#[rstest]
#[case::glob("use spam.nu *", "use spam *")]
#[case::prefixed_reload("use spam.nu *", "use spam")]
#[case::by_path("use spam.nu *", "use spam.nu *")]
#[case::imported_by_name("use spam.nu sub", "use spam")]
fn deleted_submodule_goes_away_on_reload(
    #[case] first: &str,
    #[case] again: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file("spam.nu", SPAM_WITH_SUBMODULE)?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run(first)?;
    let () = tester.run("use sub")?;
    let () = tester.run_with_data("save -f spam.nu", "export def foo [] { 'new' }")?;
    let () = tester.run(again)?;
    tester
        .run("use sub")
        .expect_error_code_eq("nu::parser::module_not_found")?;
    tester
        .run("scope modules | where name == sub | is-empty")
        .expect_value_eq(true)
}

#[test]
fn deleted_submodule_goes_away_in_the_source_unit_of_the_reload(playground: Playground) -> Result {
    playground.file("spam.nu", SPAM_WITH_SUBMODULE)?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run_with_data("save -f spam.nu", "export def foo [] { 'new' }")?;
    tester
        .run("use spam *; use sub")
        .expect_error_code_eq("nu::parser::module_not_found")
}

// The file a deleted submodule came from can still be there, and importing it binds the name.
#[rstest]
#[case::same_source_unit(&["use spam *; use sub.nu; use sub"])]
#[case::later_source_unit(&["use spam *", "use sub.nu"])]
fn importing_a_deleted_submodule_again_brings_it_back(
    #[case] again: &[&str],
    #[ignore] playground: Playground,
) -> Result {
    playground.file("sub.nu", "export def x [] { 'sub' }")?;
    playground.file(
        "spam.nu",
        "export module sub.nu; export def foo [] { 'old' }",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run_with_data("save -f spam.nu", "export def foo [] { 'new' }")?;
    for command in again {
        let () = tester.run(*command)?;
    }
    let () = tester.run("use sub")?;
    tester.run("sub x").expect_value_eq("sub")
}

#[test]
fn importing_a_deleted_submodule_in_a_block_brings_it_back_there(playground: Playground) -> Result {
    playground.file("sub.nu", "export def x [] { 'sub' }")?;
    playground.file(
        "spam.nu",
        "export module sub.nu; export def foo [] { 'old' }",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run_with_data("save -f spam.nu", "export def foo [] { 'new' }")?;
    tester
        .run("use spam *; do { use sub.nu; use sub; sub x }")
        .expect_value_eq("sub")?;
    tester
        .run("use sub")
        .expect_error_code_eq("nu::parser::module_not_found")
}

#[test]
fn submodule_added_back_after_a_reload_is_found(playground: Playground) -> Result {
    let with_sub = "export module sub.nu; export def foo [] { 'old' }";
    playground.file("sub.nu", "export def x [] { 'sub' }")?;
    playground.file("spam.nu", with_sub)?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run_with_data("save -f spam.nu", "export def foo [] { 'new' }")?;
    let () = tester.run("use spam *")?;
    let () = tester.run_with_data("save -f spam.nu", with_sub)?;
    let () = tester.run("use spam *")?;
    let () = tester.run("use sub")?;
    tester.run("sub x").expect_value_eq("sub")
}

#[test]
fn reload_keeps_your_own_module_with_a_dropped_name(playground: Playground) -> Result {
    playground.file("spam.nu", SPAM_WITH_SUBMODULE)?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run("module sub { export def x [] { 'mine' } }")?;
    let () = tester.run_with_data("save -f spam.nu", "export def foo [] { 'new' }")?;
    let () = tester.run("use spam *")?;
    let () = tester.run("use sub")?;
    tester.run("sub x").expect_value_eq("mine")
}

#[test]
fn reload_in_a_block_hides_a_dropped_submodule_only_there(playground: Playground) -> Result {
    playground.file("spam.nu", SPAM_WITH_SUBMODULE)?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run_with_data("save -f spam.nu", "export def foo [] { 'new' }")?;
    tester
        .run("do { use spam *; use sub }")
        .expect_error_code_eq("nu::parser::module_not_found")?;

    let () = tester.run("do { use spam * }")?;
    let () = tester.run("use sub")?;
    tester.run("sub x").expect_value_eq("old")?;

    let () = tester.run("use spam *")?;
    tester
        .run("use sub")
        .expect_error_code_eq("nu::parser::module_not_found")
}

// Moving names doesn't undo what you did to them since the import.
#[rstest]
#[case::your_own_definition("def foo [] { 'mine' }", "foo", "mine")]
#[case::your_own_constant("const X = 'mine'", "$X", "mine")]
fn reload_leaves_your_own_definitions_alone(
    #[case] yours: &str,
    #[case] call: &str,
    #[case] expected: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file(
        "spam.nu",
        "export def foo [] { 'old' }; export const X = 'old'",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run(yours)?;
    let () = tester.run_with_data(
        "save -f spam.nu",
        "export def foo [] { 'new' }; export const X = 'new'",
    )?;
    let () = tester.run("use spam")?;
    tester.run(call).expect_value_eq(expected)
}

#[test]
fn reload_leaves_a_hidden_command_hidden(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "export def foo [] { 'old' }; export def bar [] { 'old' }",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run("hide bar")?;
    let () = tester.run_with_data(
        "save -f spam.nu",
        "export def foo [] { 'new' }; export def bar [] { 'new' }",
    )?;
    let () = tester.run("use spam")?;
    tester.run("foo").expect_value_eq("new")?;
    tester
        .run("bar")
        .expect_error_code_eq("nu::shell::external_command")
}

// `hide <module>` reaches a bare name imported before the reload, because the reload moved it.
#[test]
fn hide_after_a_prefixed_reload_hides_earlier_bare_names(playground: Playground) -> Result {
    playground.file("spam.nu", "export def foo [] { 'old' }")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu *")?;
    let () = tester.run_with_data("save -f spam.nu", "export def foo [] { 'new' }")?;
    let () = tester.run("use spam")?;
    let () = tester.run("hide spam")?;
    tester
        .run("foo")
        .expect_error_code_eq("nu::shell::external_command")
}

// A bare module name isn't a path, so `FILE_PWD` has to come from the module's file.
#[test]
fn use_by_name_reload_sets_file_pwd(playground: Playground) -> Result {
    playground.dir("mods")?;
    playground.file("mods/foo.nu", "export def v [] { 1 }")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use mods/foo.nu")?;
    let () = tester.run_with_data(
        "save -f mods/foo.nu",
        "export-env { $env.WHERE = ($env.FILE_PWD | path basename) }",
    )?;
    let () = tester.run("use foo")?;
    tester.run("$env.WHERE").expect_value_eq("mods")
}

#[test]
fn command_added_back_after_a_reload_is_visible(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "export def foo [] { 'foo' }; export def bar [] { 'old' }",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu")?;
    let () = tester.run(r#""export def foo [] { 'foo' }" | save -f spam.nu"#)?;
    let () = tester.run("use spam.nu")?;
    tester
        .run("spam bar")
        .expect_error_code_eq("nu::shell::external_command")?;
    let () = tester
        .run(r#""export def foo [] { 'foo' }; export def bar [] { 'new' }" | save -f spam.nu"#)?;
    let () = tester.run("use spam.nu")?;
    tester.run("spam bar").expect_value_eq("new")
}

// Undoing an edit brings back the earlier version, which is still cached.
#[rstest]
#[case::prefixed("use spam.nu", "spam bar", "spam only_v2")]
#[case::glob("use spam.nu *", "bar", "only_v2")]
fn reverting_a_file_restores_its_commands(
    #[case] import: &str,
    #[case] in_v1: &str,
    #[case] in_v2: &str,
    #[ignore] playground: Playground,
) -> Result {
    const V1: &str = "export def foo [] { 'foo' }; export def bar [] { 'bar' }";
    const V2: &str = "export def foo [] { 'foo' }; export def only_v2 [] { 'v2' }";

    playground.file("spam.nu", V1)?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run(import)?;
    let () = tester.run_with_data("save -f spam.nu", V2)?;
    let () = tester.run(import)?;
    let _: Value = tester.run(in_v2)?;
    let () = tester.run_with_data("save -f spam.nu", V1)?;
    let () = tester.run(import)?;
    tester.run(in_v1).expect_value_eq("bar")?;
    tester
        .run(in_v2)
        .expect_error_code_eq("nu::shell::external_command")?;
    // The module's name now means this version again.
    let () = tester.run("hide spam")?;
    tester
        .run(in_v1)
        .expect_error_code_eq("nu::shell::external_command")
}

// Two files that share a module name are different modules, so neither one replaces the other.
#[test]
fn other_file_with_the_same_module_name_keeps_commands(playground: Playground) -> Result {
    playground.dir("a")?;
    playground.dir("b")?;
    playground.file("a/spam.nu", "export def only_a [] { 'a' }")?;
    playground.file("b/spam.nu", "export def only_b [] { 'b' }")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use a/spam.nu")?;
    let () = tester.run("use b/spam.nu")?;
    tester.run("spam only_a").expect_value_eq("a")?;
    tester.run("spam only_b").expect_value_eq("b")
}

#[test]
fn hide_after_a_reload_hides_every_command(playground: Playground) -> Result {
    playground.file(
        "spam.nu",
        "export def foo [] { 'foo' }; export def bar [] { 'bar' }",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use spam.nu")?;
    let () = tester.run(r#""export def foo [] { 'foo' }" | save -f spam.nu"#)?;
    let () = tester.run("use spam.nu")?;
    let () = tester.run("hide spam")?;
    tester
        .run("spam foo")
        .expect_error_code_eq("nu::shell::external_command")?;
    tester
        .run("spam bar")
        .expect_error_code_eq("nu::shell::external_command")
}

// A module's `@example` calls its commands by their public names (`mymod sub`). They resolve to
// the module's own commands, not to the commands the caller of `use` has under those names.
// `use` only warns about an error in an example, but `nu-check` fails on it, so `true` from
// `nu-check` means the example resolved.
#[rstest]
#[case::extra_positional("def mymod [] {}", "mymod sub", "export def sub [] { 'sub' }")]
#[case::unknown_flag(
    "def 'mymod sub' [] {}",
    "mymod sub --loud",
    "export def sub [--loud] { 'sub' }"
)]
#[case::missing_positional(
    "def 'mymod sub' [x: int] {}",
    "mymod sub",
    "export def sub [] { 'sub' }"
)]
#[case::type_mismatch(
    "def 'mymod sub' [x: int] {}",
    "mymod sub abc",
    "export def sub [x?: string] { 'sub' }"
)]
#[case::main_command(
    "def mymod [x: int] {}",
    "mymod",
    "export def main [] {}\nexport def sub [] { 'sub' }"
)]
#[case::extern_command(
    "def mymod [] {}",
    "mymod ext --flag",
    "export extern ext [--flag]\nexport def sub [] { 'sub' }"
)]
#[case::quoted_name(
    "def mymod [] {}",
    "mymod sub x 1",
    "export def 'sub x' [n: int] {}\nexport def sub [] { 'sub' }"
)]
fn use_resolves_example_to_module_commands(
    #[case] caller: &str,
    #[case] example: &str,
    #[case] module_defs: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file(
        "mymod/mod.nu",
        format!("@example 'call sub' {{ {example} }}\n{module_defs}\n"),
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run(caller)?;
    tester
        .run("nu-check --as-module mymod")
        .expect_value_eq(true)?;
    let () = tester.run("use mymod")?;
    tester.run("mymod sub").expect_value_eq("sub")
}

// A command that `export use` or `export alias` brings in has its public name in the module's
// examples, below that line or above it.
#[rstest]
#[case::main_of_other_file("export use other.nu [ main ]", "mymod other", "other")]
#[case::other_file_as_submodule("export use other.nu", "mymod other sub", "sub")]
#[case::all_of_other_file("export use other.nu *", "mymod sub", "sub")]
#[case::alias("export alias shout = str upcase", "'hi' | mymod shout", "HI")]
fn use_resolves_example_to_reexported_commands(
    #[case] reexport: &str,
    #[case] example: &str,
    #[case] expected: &str,
    #[values(true, false)] reexport_first: bool,
    #[ignore] playground: Playground,
) -> Result {
    let example_and_main =
        format!("@example 'call it' {{ {example} }}\nexport def main [] {{ 'main' }}");
    let module = if reexport_first {
        format!("{reexport}\n{example_and_main}\n")
    } else {
        format!("{example_and_main}\n{reexport}\n")
    };
    playground.file("mymod/mod.nu", module)?;
    playground.file(
        "mymod/other.nu",
        "export def main [] { 'other' }\nexport def sub [] { 'sub' }\n",
    )?;

    let mut tester = test().cwd(playground.path());
    tester
        .run("nu-check --as-module mymod")
        .expect_value_eq(true)?;
    let () = tester.run("use mymod")?;
    tester.run(example).expect_value_eq(expected)
}

// A wrong example above the `export use` line is checked again once the module knows the
// command, and only that check's error is reported: the flag, not the extra positional argument
// the first check found before `mymod other` existed. The file that `export use` loads has a
// correct example above its own `export alias`. Each module checks its own examples again, with
// its own names, so the outer example isn't checked with `other.nu`'s names and lost.
#[test]
#[deps(NU)]
fn use_warns_about_wrong_example_above_reexport(playground: Playground) -> Result {
    playground.file(
        "mymod/mod.nu",
        "@example 'call other' { mymod other --nope }\nexport def main [] { 'main' }\nexport use other.nu [ main ]\n",
    )?;
    playground.file(
        "mymod/other.nu",
        "@example 'shout' { 'hi' | other shout }\nexport def main [] { 'other' }\nexport alias shout = str upcase\n",
    )?;

    let mut tester = test().cwd(playground.path());
    tester
        .run("nu-check --as-module mymod")
        .expect_value_eq(false)?;
    let result: CompleteResult = tester.run("nu -n -c 'use mymod; mymod other' | complete")?;

    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "other");
    assert_eq!(
        result.stderr.matches("nu::parser::invalid_example").count(),
        1
    );
    assert_contains("doesn't have flag `nope`", result.stderr);
    Ok(())
}

// A submodule's example calls its command by the name its parent gives it, which the submodule
// doesn't know. With an older `mymod` in scope, that name resolves to the older command, but
// `use` only warns about it (#19692).
#[test]
fn use_new_version_with_example_in_submodule(playground: Playground) -> Result {
    playground.file("v1/mymod/mod.nu", "export def main [] { 'v1' }\n")?;
    playground.file(
        "v2/mymod/mod.nu",
        "export use rec.nu [ main ]\nexport def main [] { 'v2' }\n",
    )?;
    playground.file(
        "v2/mymod/rec.nu",
        "@example 'call rec' { mymod rec }\nexport def main [] { 'rec' }\n",
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use v1/mymod")?;
    let () = tester.run("use v2/mymod")?;
    tester.run("mymod rec").expect_value_eq("rec")
}

// Each module's examples see that module's names: the outer module's names come back after a
// nested module is parsed.
#[test]
fn use_resolves_examples_in_nested_module(playground: Playground) -> Result {
    playground.file(
        "spam/mod.nu",
        indoc::indoc! {r#"
            export module eggs {
                @example "call foo" { eggs foo }
                export def foo [] { "foo" }
            }
            @example "call bar" { spam bar }
            export def bar [] { "bar" }
        "#},
    )?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("def spam [] {}; def eggs [] {}")?;
    tester
        .run("nu-check --as-module spam")
        .expect_value_eq(true)?;
    let () = tester.run("use spam")?;
    tester.run("spam bar").expect_value_eq("bar")
}

// The public names are in scope only for the example, not for the module's command bodies.
#[test]
fn module_example_names_stay_in_the_example() -> Result {
    let code = r#"
        def mymod [] { "caller" }
        module mymod {
            @example "call sub" { mymod sub }
            export def sub [] { "sub" }
            export def other [] { mymod }
        }
        use mymod
        mymod other
    "#;

    test().run(code).expect_value_eq("caller")
}

// An error in a module's example, checked against the module's commands, fails `nu-check` but
// not `use`.
#[rstest]
#[case::no_caller_command(None, "mymod sub --no-such-flag 1 2")]
#[case::caller_command_has_the_flag(Some("def 'mymod sub' [--loud] {}"), "mymod sub --loud")]
#[case::undefined_variable(Some("def mymod [] {}"), "$nope | mymod sub")]
#[case::unexpected_end(Some("def mymod [] {}"), "mymod sub |")]
fn use_loads_module_with_error_in_example(
    #[case] caller: Option<&str>,
    #[case] example: &str,
    #[ignore] playground: Playground,
) -> Result {
    playground.file(
        "mymod/mod.nu",
        format!("@example 'call sub' {{ {example} }}\nexport def sub [] {{ 'sub' }}\n"),
    )?;

    let mut tester = test().cwd(playground.path());
    if let Some(caller) = caller {
        let () = tester.run(caller)?;
    }
    tester
        .run("nu-check --as-module mymod")
        .expect_value_eq(false)?;
    let () = tester.run("use mymod")?;
    tester.run("mymod sub").expect_value_eq("sub")
}

// `use` reports an error in an example as a warning.
#[test]
#[deps(NU)]
fn use_warns_about_error_in_example(playground: Playground) -> Result {
    playground.file(
        "mymod/mod.nu",
        "@example 'call sub' { mymod sub --no-such-flag }\nexport def sub [] { 'sub' }\n",
    )?;

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'use mymod; mymod sub' | complete")?;

    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout.trim(), "sub");
    assert_contains("nu::parser::invalid_example", result.stderr);
    Ok(())
}

// An error in the attribute itself, outside the example's code, still fails `use`.
#[test]
fn use_reports_example_without_description(playground: Playground) -> Result {
    playground.file(
        "mymod/mod.nu",
        "@example { mymod sub }\nexport def sub [] { 'sub' }\n",
    )?;

    test()
        .cwd(playground.path())
        .run("use mymod")
        .expect_error_code_eq("nu::parser::parse_mismatch_with_full_string_msg")
}

#[test]
fn use_reloaded_module_with_example_of_new_subcommand(playground: Playground) -> Result {
    playground.file("mymod/mod.nu", "export def main [] { 'old' }")?;

    let mut tester = test().cwd(playground.path());
    let () = tester.run("use mymod")?;
    let () = tester.run(
        r#"[
            '@example "call sub" { mymod sub }'
            'export def sub [] { "sub" }'
        ] | str join "\n" | save -f mymod/mod.nu"#,
    )?;
    tester
        .run("nu-check --as-module mymod")
        .expect_value_eq(true)?;
    let () = tester.run("use mymod")?;
    tester.run("mymod sub").expect_value_eq("sub")?;
    tester
        .run("scope commands | where name == 'mymod sub' | get 0.examples.0.example")
        .expect_value_eq("mymod sub")
}

// std's examples resolve to std's commands, so `use` prints no warning.
#[test]
#[deps(NU)]
fn use_std_module_with_command_of_same_name_in_scope() -> Result {
    let result: CompleteResult = test().run(
        "nu -n -c 'def iter [] {}; use std/iter; [1 2 3] | iter find {|e| $e == 2 }' | complete",
    )?;

    assert_eq!(result.stderr, "");
    assert_eq!(result.stdout.trim(), "2");
    Ok(())
}

// An unclosed example block fails `use`: the file's lexer rejects it. The export comes first, so
// the open block can't swallow it, and the example is parsed with the module's names in scope.
#[test]
fn use_reports_unclosed_module_example(playground: Playground) -> Result {
    playground.file(
        "mymod/mod.nu",
        "export def sub [] { 'sub' }\n@example 'call sub' { mymod sub\n",
    )?;

    test()
        .cwd(playground.path())
        .run("use mymod")
        .expect_error_code_eq("nu::parser::unclosed_delimiter")
}

// An unbalanced delimiter in an example fails `use` the same way. The lexer's error is the only
// report: the errors the example's own parse finds stay errors, not warnings.
#[test]
#[deps(NU)]
fn use_reports_unbalanced_module_example(playground: Playground) -> Result {
    playground.file(
        "mymod/mod.nu",
        "@example 'count' { [1 2 | length }\nexport def sub [] { 'sub' }\n",
    )?;

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'use mymod' | complete")?;

    assert_ne!(result.exit_code, 0);
    assert_contains("nu::parser::unbalanced_delimiter", &result.stderr);
    assert_contains_not("invalid_example", result.stderr);
    Ok(())
}

// Regression tests for #10618: traversing into a submodule whose name also appears as a command,
// constant, or `main` in the parent module must resolve the remaining members inside the submodule.
const SUBMODULE_WITH_MAIN_SETUP: &str = r#"
    module b {
        export def main [] { "b" }
        export def c [] { "b c" }
    }
    module a { export use b }
"#;

const SUBMODULE_WITH_CONST_SETUP: &str = r#"
    module b {
        export const X = 42
        export def c [] { "b c" }
    }
    module a { export use b }
"#;

const SUBMODULE_NAMED_MAIN_SETUP: &str = r#"
    module a {
        export def main [] { "a" }
        export module main {
            export def c [] { "c" }
        }
    }
"#;

fn assert_module_import(
    setup: &str,
    import: &str,
    expected: std::result::Result<(&str, &str), &str>,
) -> Result {
    let mut tester = test();
    let () = tester.run(setup)?;
    match expected {
        Ok((call, value)) => {
            let () = tester.run(import)?;
            tester.run(call).expect_value_eq(value)
        }
        Err(error_code) => tester.run(import).expect_error_code_eq(error_code),
    }
}

#[rstest]
#[case::non_existing_member("use a b zzz", Err("nu::parser::export_not_found"))]
#[case::list_with_non_existing_member("use a b [c zzz]", Err("nu::parser::export_not_found"))]
#[case::non_submodule_trailing_member("use a b c d", Err("nu::parser::wrong_import_pattern"))]
#[case::subcommand("use a b c", Ok(("c", "b c")))]
#[case::main_subcommand("use a b main", Ok(("b", "b")))]
#[case::list_members("use a b [c main]", Ok(("[(b) (c)] | str join ','", "b,b c")))]
#[case::glob_members("use a b *", Ok(("[(b) (c)] | str join ','", "b,b c")))]
#[case::bare_name_imports_subcommands("use a b", Ok(("[(b) (b c)] | str join ','", "b,b c")))]
#[case::list_name_imports_subcommands("use a [b]", Ok(("[(b) (b c)] | str join ','", "b,b c")))]
fn use_submodule_with_main(
    #[case] import: &str,
    #[case] expected: std::result::Result<(&str, &str), &str>,
) -> Result {
    assert_module_import(SUBMODULE_WITH_MAIN_SETUP, import, expected)
}

#[rstest]
#[case::non_existing_member("use a b zzz", Err("nu::parser::export_not_found"))]
#[case::list_with_non_existing_member("use a b [c zzz]", Err("nu::parser::export_not_found"))]
#[case::subcommand("use a b c", Ok(("c", "b c")))]
#[case::constant("use a b X", Ok(("$X | into string", "42")))]
#[case::list_members(
    "use a b [c X]",
    Ok(("[(c) ($X | into string)] | str join ','", "b c,42"))
)]
#[case::glob_members(
    "use a b *",
    Ok(("[(c) ($X | into string)] | str join ','", "b c,42"))
)]
#[case::bare_name_keeps_const("use a b", Ok(("$b.X | into string", "42")))]
fn use_submodule_with_const(
    #[case] import: &str,
    #[case] expected: std::result::Result<(&str, &str), &str>,
) -> Result {
    assert_module_import(SUBMODULE_WITH_CONST_SETUP, import, expected)
}

#[test]
fn use_submodule_keeps_parent_constant() -> Result {
    assert_module_import(
        "module a { export const foo = 5; export module foo { export const x = 1 } }",
        "use a foo",
        Ok(("$foo | into string", "5")),
    )
}

#[test]
fn use_exported_submodule_bare_keeps_all_exports() -> Result {
    let mut tester = test();
    let () = tester.run(
        r#"
            module a {
                export module b {
                    export def main [] { "b" }
                    export def c [] { "b c" }
                    export const X = 42
                }
            }
        "#,
    )?;
    let () = tester.run("use a b")?;
    tester
        .run("[(b) (b c) ($b.X | into string)] | str join ','")
        .expect_value_eq("b,b c,42")?;
    tester
        .run("use a b zzz")
        .expect_error_code_eq("nu::parser::export_not_found")
}

#[rstest]
#[case::non_existing_member("use a main zzz", Err("nu::parser::export_not_found"))]
#[case::subcommand("use a main c", Ok(("c", "c")))]
#[case::bare_main_keeps_parent_main("use a main", Ok(("a", "a")))]
fn use_submodule_named_main_with_parent_main(
    #[case] import: &str,
    #[case] expected: std::result::Result<(&str, &str), &str>,
) -> Result {
    assert_module_import(SUBMODULE_NAMED_MAIN_SETUP, import, expected)
}

#[test]
fn use_std_assert_non_existing_subcommand_errors() -> Result {
    test()
        .run("use std assert foo")
        .expect_error_code_eq("nu::parser::export_not_found")?;
    test()
        .run("use std assert [equal foo]")
        .expect_error_code_eq("nu::parser::export_not_found")?;
    test()
        .run("use std math foo")
        .expect_error_code_eq("nu::parser::export_not_found")
}

#[test]
fn use_std_assert_and_math_valid_subcommands() -> Result {
    let mut tester = test();
    let () = tester.run("use std assert equal")?;
    let () = tester.run("equal 1 1")?;

    let mut tester = test();
    let () = tester.run("use std math PI")?;
    tester.run("$PI > 3").expect_value_eq(true)
}

#[test]
fn use_deep_submodules_with_main_resolves_and_errors() -> Result {
    let setup = r#"
        module c {
            export def main [] { "c" }
            export def d [] { "c d" }
        }
        module b {
            export def main [] { "b" }
            export use c
        }
        module a {
            export use b
        }
    "#;

    assert_module_import(setup, "use a b c d", Ok(("d", "c d")))?;
    assert_module_import(setup, "use a b c zzz", Err("nu::parser::export_not_found"))
}

#[test]
fn use_main_without_submodule_trailing_member_errors() -> Result {
    let mut tester = test();
    let () = tester.run(r#"module a { export def main [] { "a" } }"#)?;
    tester
        .run("use a main zzz")
        .expect_error_code_eq("nu::parser::wrong_import_pattern")
}

// Importing a module by its file and by its directory reached the same file under two spellings:
// the first import recorded the path as written and the second recorded it with forward slashes,
// so on Windows `view files` and `scope modules` showed two names for one module. The directory
// branch now keeps a real `mod.nu` path native, so both imports record the same name. The test
// runs on every platform, but only Windows can fail it: on macOS and Linux both imports already
// record the same path.
#[test]
#[deps(NU)]
fn use_records_one_spelling_of_a_module_file(playground: Playground) -> Result {
    playground.file("mymod/mod.nu", "export def sub [] { 'sub' }\n")?;

    let names = |script: &str| -> Result<Vec<String>> {
        let out: CompleteResult = test()
            .cwd(playground.path())
            .run(format!("nu -n -c '{script}' | complete"))?;
        Ok(out
            .stdout
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| line.contains("mymod"))
            .collect())
    };

    let both = names("use mymod/mod.nu; use mymod; view files | get filename | to text")?;
    assert_eq!(
        both.len(),
        1,
        "one module file must be shown once: {both:?}"
    );

    let by_file = names("use mymod/mod.nu; view files | get filename | to text")?;
    let by_dir = names("use mymod; view files | get filename | to text")?;
    assert_eq!(by_file.len(), 1, "expected one mymod entry: {by_file:?}");
    assert_eq!(by_dir.len(), 1, "expected one mymod entry: {by_dir:?}");
    assert_eq!(
        by_file, by_dir,
        "a module must not change spelling with the way it was imported"
    );
    Ok(())
}

#[test]
#[deps(NU)]
fn module_file_scope_source(playground: Playground) -> Result {
    playground.file("src.nu", "{x: 1} | merge {score: 42} | to nuon")?;
    for source in ["source", "source-env"] {
        playground.file("sm.nu", format!("export def go [] {{ {source} src.nu }}"))?;
        let wrapper = "def merge [a] { {score: 0} }";
        check_module_scope(
            &playground,
            &format!("{wrapper}; use sm.nu; {source} src.nu"),
            "{score: 0}",
            None,
        )?;
        check_module_scope(
            &playground,
            &format!("{wrapper}; {source} src.nu; use sm.nu; sm go"),
            "{x: 1, score: 42}",
            None,
        )?;
    }
    Ok(())
}

#[test]
#[deps(NU)]
fn module_file_scope_hide(playground: Playground) -> Result {
    playground.file(
        "hx.nu",
        r#"export def go [] { hide nu; nu -n -c "print external" }"#,
    )?;
    check_module_scope(
        &playground,
        r#"def nu [...rest] { "wrapper" }; use hx.nu; hx go"#,
        "external",
        None,
    )
}

#[test]
#[deps(NU)]
fn module_file_scope_type_alias(playground: Playground) -> Result {
    playground.file("ty.nu", "export def go [x: myint] { $x + 1 }")?;
    check_module_scope(
        &playground,
        "type myint = int; use ty.nu; ty go 1",
        "2",
        Some("myint"),
    )?;
    playground.file(
        "local.nu",
        "type myint = int; export def go [x: myint] { $x + 1 }",
    )?;
    check_module_scope(
        &playground,
        "type myint = string; use local.nu; local go 1",
        "2",
        None,
    )?;
    playground.file(
        "tyhide.nu",
        "export def go [] { hide myint; def inner [x: myint] { $x }; inner 1 }",
    )?;
    // A `type` that the module declares and hides is not the importer's either.
    playground.file(
        "tyown.nu",
        "type myint = int; export def go [] { hide myint; def inner [x: myint] { $x }; inner 1 }",
    )?;
    for module in ["tyhide", "tyown"] {
        let code = format!("type myint = int; use {module}.nu; {module} go");
        let result: CompleteResult = test()
            .cwd(playground.path())
            .run_with_data("let code; nu -n --no-history -c $code | complete", code)?;
        assert_contains("nu::parser::unknown_type", &result.stderr);
    }
    Ok(())
}

#[test]
#[deps(NU)]
fn module_file_scope_unlet(playground: Playground) -> Result {
    playground.file("un.nu", "export def probe [] { const k = 1; unlet $k; $k }")?;
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n --no-history -c 'const k = 2; use un.nu; un probe' | complete")?;
    assert_contains("nu::parser::variable_not_found", &result.stderr);
    Ok(())
}

#[test]
#[deps(NU)]
fn module_file_scope_oneof(playground: Playground) -> Result {
    playground.file("lost.nu", "def go2 [x: oneof<list<int>, list<any>>] { $x | length }; export def probe [] { go2 [(helper) foo]; helper }")?;
    check_module_scope(
        &playground,
        "def helper [] { 3 }; use lost.nu; lost probe",
        "3",
        Some("helper"),
    )
}

// #7291: later blocks see earlier assignments.
#[test]
fn multiple_export_env_read() -> Result {
    let mut tester = test();
    let () = tester.run(indoc::indoc! {"
        module m {
            export-env { $env.FOO = 'foo' }
            export-env { $env.BAR = $env.FOO + 'bar' }
        }
    "})?;
    let () = tester.run("use m")?;
    tester.run("$env.BAR").expect_value_eq("foobar")
}

// #7291: an error stops import without leaking any changes.
#[test]
fn multiple_export_env_error() -> Result {
    let mut tester = test();
    let () = tester.run(indoc::indoc! {"
        module m {
            export-env { $env.FOO = 'partial'; error make {msg: 'first'} }
            export-env { $env.BAR = 'bar' }
        }
    "})?;
    tester
        .run("try { use m } catch {|e| $e.msg }")
        .expect_value_eq("first")?;
    tester.run("$env.FOO?").expect_value_eq(())?;
    tester.run("$env.BAR?").expect_value_eq(())
}

// #7291: both blocks see module paths and the caller gets its paths back.
#[test]
fn multiple_export_env_paths(playground: Playground) -> Result {
    playground.file(
        "multi.nu",
        indoc::indoc! {"
        export-env { $env.FIRST_DIR = $env.FILE_PWD; $env.FIRST_FILE = $env.CURRENT_FILE }
        export-env { $env.SECOND_DIR = $env.FILE_PWD; $env.SECOND_FILE = $env.CURRENT_FILE }
    "},
    )?;
    let mut tester = test().cwd(playground.path());
    let dir: Value = tester.run("$env.PWD | path expand")?;
    let file: Value = tester.run("'multi.nu' | path expand")?;
    let before: Value = tester.run("[$env.FILE_PWD? $env.CURRENT_FILE?]")?;
    let () = tester.run("use multi.nu")?;
    tester
        .run("$env.FIRST_DIR | path expand")
        .expect_value_eq(dir.clone())?;
    tester
        .run("$env.FIRST_FILE | path expand")
        .expect_value_eq(file.clone())?;
    tester
        .run("$env.SECOND_DIR | path expand")
        .expect_value_eq(dir)?;
    tester
        .run("$env.SECOND_FILE | path expand")
        .expect_value_eq(file)?;
    tester
        .run("[$env.FILE_PWD? $env.CURRENT_FILE?]")
        .expect_value_eq(before)
}

// #7291: has_env_block distinguishes multiple blocks from none.
#[test]
fn multiple_export_env_scope() -> Result {
    let mut tester = test();
    let () = tester.run(indoc::indoc! {"
        module m {
            export-env { $env.FOO = 'foo' }
            export-env { $env.BAR = 'bar' }
        }
    "})?;
    let () = tester.run("module blank {}")?;
    tester
        .run("scope modules | where name == m | first | get has_env_block")
        .expect_value_eq(true)?;
    tester
        .run("scope modules | where name == blank | first | get has_env_block")
        .expect_value_eq(false)
}
