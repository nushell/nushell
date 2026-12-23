use nu_test_support::prelude::*;
use rstest::rstest;

use crate::repl::tests::{TestResult, fail_test, run_test};

// The fix for #5985 must not hide a later definition in the same block.
#[rstest]
fn hide_before_definition_in_same_block(#[values("foo", "length")] name: &str) -> TestResult {
    run_test(
        &format!("hide {name}; def {name} [] {{ 'new' }}; {name}"),
        "new",
    )
}

/// A `hide` in a nested block hides the name in that block only, even when the block never runs.
#[rstest]
fn hide_in_nested_block_stays_in_block(
    #[values(
        r#"def myfoosymbol [] { "myfoosymbol" }"#,
        r#"alias myfoosymbol = echo "myfoosymbol""#,
        r#"module spam { export def myfoosymbol [] { "myfoosymbol" } }; use spam myfoosymbol"#
    )]
    definition: &str,
    #[values(
        "do { hide myfoosymbol }",
        "if false { hide myfoosymbol }",
        "def g [] { hide myfoosymbol }"
    )]
    block: &str,
) -> Result {
    test()
        .run(format!("{definition}; {block}; myfoosymbol"))
        .expect_value_eq("myfoosymbol")
}

#[test]
fn hide_in_nested_block_hides_inside_it() -> TestResult {
    fail_test(
        r#"def myfoosymbol [] { "myfoosymbol" }; do { hide myfoosymbol; myfoosymbol }"#,
        "external_command",
    )
}

/// The same with the definition in an earlier source unit, as in the REPL or a config file.
#[test]
fn hide_in_nested_block_stays_in_block_across_source_units() -> Result {
    let mut tester = test();
    let () = tester.run(r#"def myfoosymbol [] { "myfoosymbol" }"#)?;
    let () = tester.run("do { hide myfoosymbol }")?;
    tester.run("myfoosymbol").expect_value_eq("myfoosymbol")
}

#[test]
fn hide_type_alias_in_nested_block_stays_in_block() -> Result {
    test()
        .run("type Id = int; do { hide Id }; let x: Id = 1; $x")
        .expect_value_eq(1)
}

// TODO: Test the use/hide tests also as separate lines in REPL (i.e., with  merging the delta in between)
#[test]
fn hides_def() -> TestResult {
    fail_test(
        r#"def myfoosymbol [] { "myfoosymbol" }; hide myfoosymbol; myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_alias() -> TestResult {
    fail_test(
        r#"alias myfoosymbol = echo "myfoosymbol"; hide myfoosymbol; myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_env() -> Result {
    let code = r#"
        $env.myfoosymbol = "myfoosymbol"
        hide-env myfoosymbol
        $env.myfoosymbol
    "#;
    match test().run(code).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { .. } => Ok(()),
        err => Err(err.into()),
    }
}

#[test]
fn hides_def_then_redefines() -> TestResult {
    // this one should fail because of predecl -- cannot have more defs with the same name in a
    // block
    fail_test(
        r#"def myfoosymbol [] { "myfoosymbol" }; hide myfoosymbol; def myfoosymbol [] { "bar" }; myfoosymbol"#,
        "defined more than once",
    )
}

#[ignore = "TODO: We'd need to make predecls work with hiding as well"]
#[test]
fn hides_alias_then_redefines() -> TestResult {
    run_test(
        r#"alias myfoosymbol = echo "myfoosymbol"; hide myfoosymbol; alias myfoosymbol = echo "myfoosymbol"; myfoosymbol"#,
        "myfoosymbol",
    )
}

#[test]
fn hides_env_then_redefines() -> Result {
    let code = r#"
        $env.myfoosymbol = "myfoosymbol"
        hide-env myfoosymbol
        $env.myfoosymbol = "bar"
        $env.myfoosymbol
    "#;
    test().run(code).expect_value_eq("bar")
}

#[test]
fn hide_env_affects_stack_and_engine_state() -> Result {
    let mut tester = test();
    let () = tester.run(r#"$env.AAAA = "before""#)?;
    let code = r#"
        $env.AAAA = "after"
        hide-env AAAA
    "#;
    let () = tester.run(code)?;
    match tester.run("$env.AAAA").expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { envvar_name, .. } if envvar_name == "AAAA" => Ok(()),
        err => Err(err.into()),
    }
}

#[test]
fn hides_def_in_scope_1() -> TestResult {
    fail_test(
        r#"def myfoosymbol [] { "myfoosymbol" }; do { hide myfoosymbol; myfoosymbol }"#,
        "external_command",
    )
}

#[test]
fn hides_def_in_scope_2() -> TestResult {
    run_test(
        r#"def myfoosymbol [] { "myfoosymbol" }; do { def myfoosymbol [] { "bar" }; hide myfoosymbol; myfoosymbol }"#,
        "myfoosymbol",
    )
}

#[test]
fn hides_def_in_scope_3() -> TestResult {
    fail_test(
        r#"def myfoosymbol [] { "myfoosymbol" }; do { hide myfoosymbol; def myfoosymbol [] { "bar" }; hide myfoosymbol; myfoosymbol }"#,
        "external_command",
    )
}

#[test]
fn hides_def_in_scope_4() -> TestResult {
    fail_test(
        r#"def myfoosymbol [] { "myfoosymbol" }; do { def myfoosymbol [] { "bar" }; hide myfoosymbol; hide myfoosymbol; myfoosymbol }"#,
        "external_command",
    )
}

#[test]
fn hides_alias_in_scope_1() -> TestResult {
    fail_test(
        r#"alias myfoosymbol = echo "myfoosymbol"; do { hide myfoosymbol; myfoosymbol }"#,
        "external_command",
    )
}

#[test]
fn hides_alias_in_scope_2() -> TestResult {
    run_test(
        r#"alias myfoosymbol = echo "myfoosymbol"; do { alias myfoosymbol = echo "bar"; hide myfoosymbol; myfoosymbol }"#,
        "myfoosymbol",
    )
}

#[test]
fn hides_alias_in_scope_3() -> TestResult {
    fail_test(
        r#"alias myfoosymbol = echo "myfoosymbol"; do { hide myfoosymbol; alias myfoosymbol = echo "bar"; hide myfoosymbol; myfoosymbol }"#,
        "external_command",
    )
}

#[test]
fn hides_alias_in_scope_4() -> TestResult {
    fail_test(
        r#"alias myfoosymbol = echo "myfoosymbol"; do { alias myfoosymbol = echo "bar"; hide myfoosymbol; hide myfoosymbol; myfoosymbol }"#,
        "external_command",
    )
}

#[test]
fn hides_env_in_scope_1() -> Result {
    let code = r#"
        $env.myfoosymbol = "myfoosymbol"
        do {
            hide-env myfoosymbol
            $env.myfoosymbol
        }
    "#;
    match test().run(code).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { .. } => Ok(()),
        err => Err(err.into()),
    }
}

#[test]
fn hides_env_in_scope_2() -> Result {
    let code = r#"
        $env.myfoosymbol = "myfoosymbol"
        do {
            $env.myfoosymbol = "bar"
            hide-env myfoosymbol
            $env.myfoosymbol
        }
    "#;
    match test().run(code).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { .. } => {}
        err => return Err(err.into()),
    }

    let outer_preserved = r#"
        $env.myfoosymbol = "myfoosymbol"
        do {
            $env.myfoosymbol = "bar"
            hide-env myfoosymbol
        }
        $env.myfoosymbol
    "#;
    test().run(outer_preserved).expect_value_eq("myfoosymbol")
}

#[test]
fn hides_env_in_scope_3() -> Result {
    let code = r#"
        $env.myfoosymbol = "myfoosymbol"
        do {
            hide-env myfoosymbol
            $env.myfoosymbol = "bar"
            hide-env myfoosymbol
            $env.myfoosymbol
        }
    "#;
    match test().run(code).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { .. } => Ok(()),
        err => Err(err.into()),
    }
}

#[test]
fn hides_env_in_scope_4() -> Result {
    let code = r#"
        $env.myfoosymbol = "myfoosymbol"
        do {
            $env.myfoosymbol = "bar"
            hide-env myfoosymbol
            hide-env myfoosymbol
            $env.myfoosymbol
        }
    "#;
    match test().run(code).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { .. } => Ok(()),
        err => Err(err.into()),
    }
}

#[test]
#[ignore]
fn hide_def_twice_not_allowed() -> TestResult {
    fail_test(
        r#"def myfoosymbol [] { "myfoosymbol" }; hide myfoosymbol; hide myfoosymbol"#,
        "did not find",
    )
}

#[test]
#[ignore]
fn hide_alias_twice_not_allowed() -> TestResult {
    fail_test(
        r#"alias myfoosymbol = echo "myfoosymbol"; hide myfoosymbol; hide myfoosymbol"#,
        "did not find",
    )
}

#[test]
fn hide_env_twice_not_allowed() -> Result {
    let code = r#"
        $env.myfoosymbol = "myfoosymbol"
        hide-env myfoosymbol
        hide-env myfoosymbol
    "#;
    match test().run(code).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { .. } => Ok(()),
        err => Err(err.into()),
    }
}

#[test]
fn hide_env_twice_allowed() -> Result {
    let code = r#"
        $env.myfoosymbol = "myfoosymbol"
        hide-env myfoosymbol
        hide-env -i myfoosymbol
        $env.myfoosymbol
    "#;
    match test().run(code).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { .. } => Ok(()),
        err => Err(err.into()),
    }
}

#[test]
fn hides_def_runs_env() -> TestResult {
    run_test(
        r#"$env.myfoosymbol = "bar"; def myfoosymbol [] { "myfoosymbol" }; hide myfoosymbol; $env.myfoosymbol"#,
        "bar",
    )
}

#[test]
fn hides_def_import_1() -> TestResult {
    fail_test(
        r#"module myspammodule { export def myfoosymbol [] { "myfoosymbol" } }; use myspammodule; hide myspammodule myfoosymbol; myspammodule myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_def_import_2() -> TestResult {
    fail_test(
        r#"module myspammodule { export def myfoosymbol [] { "myfoosymbol" } }; use myspammodule; hide myspammodule; myspammodule myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_def_import_3() -> TestResult {
    fail_test(
        r#"module myspammodule { export def myfoosymbol [] { "myfoosymbol" } }; use myspammodule; hide myspammodule [myfoosymbol]; myspammodule myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_def_import_4() -> TestResult {
    fail_test(
        r#"module myspammodule { export def myfoosymbol [] { "myfoosymbol" } }; use myspammodule myfoosymbol; hide myfoosymbol; myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_def_import_5() -> TestResult {
    fail_test(
        r#"module myspammodule { export def myfoosymbol [] { "myfoosymbol" } }; use myspammodule *; hide myfoosymbol; myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_def_import_6() -> TestResult {
    fail_test(
        r#"module myspammodule { export def myfoosymbol [] { "myfoosymbol" } }; use myspammodule *; hide myspammodule *; myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_def_import_then_reimports() -> TestResult {
    run_test(
        r#"module myspammodule { export def myfoosymbol [] { "myfoosymbol" } }; use myspammodule myfoosymbol; hide myfoosymbol; use myspammodule myfoosymbol; myfoosymbol"#,
        "myfoosymbol",
    )
}

#[test]
fn hides_alias_import_1() -> TestResult {
    fail_test(
        r#"module myspammodule { export alias myfoosymbol = echo "myfoosymbol" }; use myspammodule; hide myspammodule myfoosymbol; myspammodule myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_alias_import_2() -> TestResult {
    fail_test(
        r#"module myspammodule { export alias myfoosymbol = echo "myfoosymbol" }; use myspammodule; hide myspammodule; myspammodule myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_alias_import_3() -> TestResult {
    fail_test(
        r#"module myspammodule { export alias myfoosymbol = echo "myfoosymbol" }; use myspammodule; hide myspammodule [myfoosymbol]; myspammodule myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_alias_import_4() -> TestResult {
    fail_test(
        r#"module myspammodule { export alias myfoosymbol = echo "myfoosymbol" }; use myspammodule myfoosymbol; hide myfoosymbol; myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_alias_import_5() -> TestResult {
    fail_test(
        r#"module myspammodule { export alias myfoosymbol = echo "myfoosymbol" }; use myspammodule *; hide myfoosymbol; myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_alias_import_6() -> TestResult {
    fail_test(
        r#"module myspammodule { export alias myfoosymbol = echo "myfoosymbol" }; use myspammodule *; hide myspammodule *; myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_alias_import_then_reimports() -> TestResult {
    run_test(
        r#"module myspammodule { export alias myfoosymbol = echo "myfoosymbol" }; use myspammodule myfoosymbol; hide myfoosymbol; use myspammodule myfoosymbol; myfoosymbol"#,
        "myfoosymbol",
    )
}

#[test]
fn hides_env_import_1() -> Result {
    let code = r#"
        module myspammodule {
            export-env { $env.myfoosymbol = "myfoosymbol" }
        }
        use myspammodule
        hide-env myfoosymbol
        $env.myfoosymbol
    "#;
    match test().run(code).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { .. } => Ok(()),
        err => Err(err.into()),
    }
}

#[test]
fn hides_def_runs_env_import() -> TestResult {
    run_test(
        r#"module myspammodule { export-env { $env.myfoosymbol = "myfoosymbol" }; export def myfoosymbol [] { "bar" } }; use myspammodule myfoosymbol; hide myfoosymbol; $env.myfoosymbol"#,
        "myfoosymbol",
    )
}

#[test]
fn hides_def_and_env_import_1() -> Result {
    let code = r#"
        module myspammodule {
            export-env { $env.myfoosymbol = "myfoosymbol" }
            export def myfoosymbol [] { "bar" }
        }
        use myspammodule myfoosymbol
        hide myfoosymbol
        hide-env myfoosymbol
        $env.myfoosymbol
    "#;
    match test().run(code).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { .. } => Ok(()),
        err => Err(err.into()),
    }
}

#[test]
fn use_def_import_after_hide() -> TestResult {
    run_test(
        r#"module myspammodule { export def myfoosymbol [] { "myfoosymbol" } }; use myspammodule myfoosymbol; hide myfoosymbol; use myspammodule myfoosymbol; myfoosymbol"#,
        "myfoosymbol",
    )
}

#[test]
fn use_env_import_after_hide() -> Result {
    let code = r#"
        module myspammodule {
            export-env { $env.myfoosymbol = "myfoosymbol" }
        }
        use myspammodule
        hide-env myfoosymbol
        use myspammodule
        $env.myfoosymbol
    "#;
    test().run(code).expect_value_eq("myfoosymbol")
}

#[test]
fn hide_shadowed_decl() -> TestResult {
    run_test(
        r#"module myspammodule { export def myfoosymbol [] { "bar" } }; def myfoosymbol [] { "myfoosymbol" }; do { use myspammodule myfoosymbol; hide myfoosymbol; myfoosymbol }"#,
        "myfoosymbol",
    )
}

#[test]
fn hide_shadowed_env() -> Result {
    let code = r#"
        module myspammodule {
            export-env { $env.myfoosymbol = "bar" }
        }
        $env.myfoosymbol = "myfoosymbol"
        do {
            use myspammodule
            hide-env myfoosymbol
            $env.myfoosymbol
        }
    "#;
    match test().run(code).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { .. } => {}
        err => return Err(err.into()),
    }

    let outer_preserved = r#"
        module myspammodule {
            export-env { $env.myfoosymbol = "bar" }
        }
        $env.myfoosymbol = "myfoosymbol"
        do {
            use myspammodule
            hide-env myfoosymbol
        }
        $env.myfoosymbol
    "#;
    test().run(outer_preserved).expect_value_eq("myfoosymbol")
}

#[test]
fn hides_all_decls_within_scope() -> TestResult {
    fail_test(
        r#"module myspammodule { export def myfoosymbol [] { "bar" } }; def myfoosymbol [] { "myfoosymbol" }; use myspammodule myfoosymbol; hide myfoosymbol; myfoosymbol"#,
        "external_command",
    )
}

#[test]
fn hides_all_envs_within_scope() -> Result {
    let code = r#"
        module myspammodule {
            export-env { $env.myfoosymbol = "bar" }
        }
        $env.myfoosymbol = "myfoosymbol"
        use myspammodule
        hide-env myfoosymbol
        $env.myfoosymbol
    "#;
    match test().run(code).expect_shell_error()? {
        ShellError::EnvVarNotFoundAtRuntime { .. } => Ok(()),
        err => Err(err.into()),
    }
}

#[test]
fn hides_main_import_1() -> TestResult {
    fail_test(
        r#"module myspammodule { export def main [] { "myfoosymbol" } }; use myspammodule; hide myspammodule; myspammodule"#,
        "external_command",
    )
}

#[test]
fn hides_main_import_2() -> TestResult {
    fail_test(
        r#"module myspammodule { export def main [] { "myfoosymbol" } }; use myspammodule; hide myspammodule main; myspammodule"#,
        "external_command",
    )
}

#[test]
fn hides_main_import_3() -> TestResult {
    fail_test(
        r#"module myspammodule { export def main [] { "myfoosymbol" } }; use myspammodule; hide myspammodule [ main ]; myspammodule"#,
        "external_command",
    )
}

#[test]
fn hides_main_import_4() -> TestResult {
    fail_test(
        r#"module myspammodule { export def main [] { "myfoosymbol" } }; use myspammodule; hide myspammodule *; myspammodule"#,
        "external_command",
    )
}

// `hide <module>` undoes a glob import as well as a prefixed one.
#[rstest]
#[case::def(r#"module spam { export def foo [] { "foo" } }; use spam *; hide spam; foo"#)]
#[case::alias(r#"module spam { export alias foo = echo "foo" }; use spam *; hide spam; foo"#)]
#[case::main(r#"module spam { export def main [] { "foo" } }; use spam *; hide spam; spam"#)]
#[case::submodule(
    r#"module spam { export module sub { export def foo [] { "foo" } } }; use spam *; hide spam; sub foo"#
)]
#[case::both_prefixed(
    r#"module spam { export def foo [] { "foo" } }; use spam; use spam *; hide spam; spam foo"#
)]
#[case::both_bare(
    r#"module spam { export def foo [] { "foo" } }; use spam; use spam *; hide spam; foo"#
)]
fn hide_module_hides_glob_import(#[case] code: &str) -> TestResult {
    fail_test(code, "external_command")
}

// A command of yours with the same name as one of the module's isn't the module's to hide.
#[rstest]
#[case::prefixed_import(
    r#"module spam { export def foo [] { "spam" } }; use spam; def foo [] { "mine" }; hide spam; foo"#
)]
#[case::defined_after_glob(
    r#"module spam { export def foo [] { "spam" } }; use spam *; def foo [] { "mine" }; hide spam; foo"#
)]
#[case::outer_scope_main(
    r#"module spam { export def main [] { "spam" } }; def spam [] { "mine" }; do { use spam; hide spam; spam }"#
)]
fn hide_module_keeps_own_definitions(#[case] code: &str) -> TestResult {
    run_test(code, "mine")
}

// Hooks run `hide <module>` over and over, so hiding what's already gone stays quiet.
#[rstest]
#[case::prefixed(
    r#"module spam { export def foo [] { "foo" } }; use spam; hide spam; hide spam; "ok""#
)]
#[case::glob(
    r#"module spam { export def foo [] { "foo" } }; use spam *; hide spam; hide spam; "ok""#
)]
#[case::never_imported(r#"module spam { export def foo [] { "foo" } }; hide spam; "ok""#)]
#[case::unknown(r#"hide nothing_here; "ok""#)]
fn hide_with_nothing_left_is_silent(#[case] code: &str) -> TestResult {
    run_test(code, "ok")
}
