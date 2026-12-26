use rstest::rstest;

use nu_protocol::{IntoPipelineData, PipelineMetadata, Span};
use nu_test_support::prelude::*;

/// checks that garbage is highlighted as error
#[rstest]
#[case::out_pipe_as_garbage("ps out>| $in", "garbage")]
#[case::out_pipe_as_garbage_external("^ps out>| $in", "garbage")]
#[case::out_pipe_as_garbage_without_following_elements("ps out>|", "garbage")]
#[case::and_and_as_garbage("^foobar && ls", "garbage")]
#[case::number_redirection_as_garbage("^foobar 2> err", "garbage")]
#[case::number_merged_redirection_as_garbage("^foobar 2>&1 err", "garbage")]
#[case::redirection_pipe_has_a_redirection_part("^ls o+e>| ls", "redirection")]
#[case::redirection_pipe_has_a_pipe_part("^ls e>| ls", "pipe")]
#[case::separate_redirection_pipe_has_a_redirection_part("^ls o> foo e>| ls", "redirection")]
#[case::separate_redirection_pipe_has_a_pipe_part("^ls o> foo e>| ls", "pipe")]
#[case::separate_redirection_pipe_garbage("^ls e> foo o>| ls", "garbage")]
#[case::separate_redirection_pipe_garbage_with_a_redirection_part(
    "^ls e> foo o>| ls",
    "redirection"
)]
// https://github.com/nushell/nushell/issues/18369
#[case::leading_pipe("| ls", "garbage")]
#[case::wrong_keyword("try {} foo", "garbage")]
fn nu_highlight_color_detection(#[case] cmd: &str, #[case] shape: &str) -> Result {
    let mut tester = test();
    let () = tester.run_with_data("let color = $in", "#112233")?;
    let () = tester.run(format!("$env.config.color_config.shape_{} = $color", shape))?;
    tester
        .run_with_data("nu-highlight | $in has (ansi $color)", cmd)
        .expect_value_eq(true)
}

#[test]
fn nu_highlight_use_std_is_not_garbage() -> Result {
    let mut tester = test();
    let () = tester.run_with_data("let color = $in", "#112233")?;
    let () = tester.run("$env.config.color_config.shape_garbage = $color")?;
    tester
        .run("'use std' | nu-highlight | $in has (ansi $color)")
        .expect_value_eq(false)
}

#[test]
fn nu_highlight_not_expr() -> Result {
    test()
        .run("'not false' | nu-highlight | ansi strip")
        .expect_value_eq("not false")
}

#[test]
fn nu_highlight_where_row_condition() -> Result {
    test()
        .run("'ls | where a b 12345(' | nu-highlight | ansi strip")
        .expect_value_eq("ls | where a b 12345(")
}

#[test]
#[deps(NU)]
fn nu_highlight_aliased_external_resolved() -> Result {
    let code = "
        $env.config.highlight_resolved_externals = true
        $env.config.color_config.shape_external_resolved = '#ffffff'
        alias fff = ^nu
        ('fff' | nu-highlight) has (ansi $env.config.color_config.shape_external_resolved)
    ";
    test().run(code).expect_value_eq(true)
}

#[test]
fn nu_highlight_aliased_external_unresolved() -> Result {
    let code = "
        $env.config.highlight_resolved_externals = true
        $env.config.color_config.shape_external = '#ffffff'
        alias fff = ^nonexist
        ('fff' | nu-highlight) has (ansi $env.config.color_config.shape_external)
    ";
    test().run(code).expect_value_eq(true)
}

#[rstest]
#[case::alias("alias foo = E=ENV ^env", "external", "env")]
#[case::no_args("alias foo = E=ENV", "external", "E=ENV")]
#[case::export_alias("export alias foo = E=ENV ^env", "external", "env")]
#[case::env_shorthand("E=ENV ^env", "external", "env")]
#[case::command_defined_later("alias foo = bar 1; def bar [a] {}", "external", "bar")]
#[case::equals_argument("alias foo = ^echo a = b", "externalarg", "=")]
fn nu_highlight_alias_call(#[case] cmd: &str, #[case] shape: &str, #[case] text: &str) -> Result {
    let code = format!(
        r#"
        let color = '#112233'
        $env.config.color_config.shape_{shape} = $color
        ('{cmd}' | nu-highlight) has $"(ansi $color){text}"
        "#
    );
    test().run(code).expect_value_eq(true)
}

#[test]
fn nu_highlight_removes_content_type_metadata() -> Result {
    let in_meta = Some(
        PipelineMetadata::default()
            .with_content_type(Some("application/x-nuscript".into()))
            .with_data_source(nu_protocol::DataSource::FilePath("test.nu".into())),
    );
    let data = "nu-highlight"
        .into_value(Span::unknown())
        .into_pipeline_data_with_metadata(in_meta.clone());

    let out_meta = test()
        .run_raw_with_data("nu-highlight", data)?
        .take_metadata();

    assert_eq!(out_meta, in_meta.map(|m| m.with_content_type(None)));
    Ok(())
}

#[test]
fn nu_highlight_alias_env_shorthand_does_not_repeat_text() -> Result {
    test()
        .run(r#""alias f = FOO=bar echo hi\nprint 1\nf" | nu-highlight | ansi strip"#)
        .expect_value_eq("alias f = FOO=bar echo hi\nprint 1\nf")
}

#[rstest]
#[case::if_keyword("if true { 1 }", "if")]
#[case::try_keyword("try { 1 }", "try")]
#[case::match_keyword("match 1 { _ => 1 }", "match")]
#[case::let_keyword("let x = 1", "let")]
#[case::mut_keyword("mut x = 1", "mut")]
#[case::def_keyword("def foo [] {}", "def")]
#[case::alias_keyword("alias foo = ls", "alias")]
#[case::use_keyword("use std", "use")]
fn nu_highlight_parser_keywords(#[case] cmd: &str, #[case] keyword: &str) -> Result {
    let code = format!(
        r#"
        let color = '#112233'
        $env.config.color_config.shape_keyword = $color
        ('{cmd}' | nu-highlight) has $"(ansi $color){keyword}"
        "#
    );
    test().run(code).expect_value_eq(true)
}
