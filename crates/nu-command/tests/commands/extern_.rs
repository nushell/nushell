use nu_test_support::prelude::*;
use pretty_assertions::assert_matches;
use rstest::rstest;

#[test]
fn custom_command_takes_precedence_over_multiword_extern() -> Result {
    // https://github.com/nushell/nushell/issues/13453
    // `extern "foo bar"` only gives the external program a signature; it must not
    // stop `foo bar` from calling a custom command named `foo`.
    test()
        .run(r#"def --wrapped foo [...rest: string] { $rest | str join '|' }; extern "foo bar" [--baz: string]; foo bar"#)
        .expect_value_eq("bar")
}

#[test]
fn merged_custom_command_takes_precedence_over_multiword_extern() -> Result {
    // A `def` from an earlier REPL line (or config) is permanent when a later
    // line declares a multi-word extern; the extern must not take precedence.
    test()
        .run_multiple([
            "def --wrapped foo [...rest: string] { $rest | str join '|' }",
            "extern 'foo bar' []; foo bar",
        ])
        .expect_value_eq("bar")
}

#[test]
fn inner_longer_extern_shadows_outer_longer_extern() -> Result {
    // The innermost extern decides whether a custom command from an outer scope is shadowed.
    test()
        .run("extern 'a b c' []; do { def --wrapped a [...rest: string] { 'a' }; do { extern 'a b' []; a b c } }")
        .expect_error_code_eq("nu::shell::external_command")
}

#[test]
fn alias_of_custom_command_takes_precedence_over_multiword_extern() -> Result {
    // https://github.com/nushell/nushell/issues/13453
    // An alias of the custom command follows the same rule as the command itself.
    test()
        .run(r#"def --wrapped foo [...rest: string] { $rest | str join '|' }; extern "foo bar" [--baz: string]; alias g = foo; g bar"#)
        .expect_value_eq("bar")
}

#[test]
fn strict_extern_rejects_unknown_long_flag() -> Result {
    let err = test()
        .run(r#"extern --strict "git status" [--short(-s)]; git status --shrt"#)
        .expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::UnknownFlag(_, flag, _, help)
            if flag == "shrt" && help == "Did you mean: `--short`?"
    );
    Ok(())
}

#[test]
fn strict_extern_rejects_unknown_short_flag() -> Result {
    let err = test()
        .run(r#"export extern --strict "git status" [--short(-s)]; git status -x"#)
        .expect_parse_error()?;
    assert_matches!(err, ParseError::UnknownFlag(_, flag, _, _) if flag == "-x");
    Ok(())
}

#[test]
fn strict_extern_from_module() -> Result {
    let code = r#"
        module git { export extern --strict "git status" [--short(-s)] }
        use git "git status"
        git status --shrt
    "#;
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(err, ParseError::UnknownFlag(_, flag, _, _) if flag == "shrt");
    Ok(())
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn strict_extern_forwards_double_dash() -> Result {
    // `cococo` rejects `--x` as an option, so this only works if `--` reaches it.
    test()
        .run("extern --strict cococo []; cococo -- --x")
        .expect_value_eq("--x")
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn strict_extern_accepts_help() -> Result {
    let result: CompleteResult =
        test().run("extern --strict cococo []; cococo --help | complete")?;
    assert_contains("Usage: cococo", result.stdout);
    Ok(())
}

#[rstest]
#[case::regular("extern cococo [--help ...rest]")]
#[case::strict("extern --strict cococo [--help ...rest]")]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn extern_forwards_declared_help_flag(#[case] declaration: &str) -> Result {
    let code = format!("{declaration}; cococo --help | complete");
    let result: CompleteResult = test().run(code)?;
    assert_contains("Usage: cococo", result.stdout);
    Ok(())
}

#[test]
fn strict_extern_reports_params_glued_to_name() -> Result {
    let err = test()
        .run("extern --strict foo[--x]")
        .expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::LabeledErrorWithHelp { error, .. }
            if error == "no space between name and parameters"
    );
    Ok(())
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn strict_extern_as_module_main() -> Result {
    let code = "module cococo { export extern --strict main [--a] }; use cococo";
    let err = test()
        .run(format!("{code}; cococo --b"))
        .expect_parse_error()?;
    assert_matches!(err, ParseError::UnknownFlag(_, flag, _, _) if flag == "b");
    test()
        .run(format!("{code}; cococo -- --b"))
        .expect_value_eq("--b")
}

#[rstest]
#[case::count("-10", "-1")]
#[case::short_variable("-$n", "-$")]
#[case::short_subexpression("-($n)", "-3")]
#[case::long_subexpression("--($flag)", "--x")]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn strict_extern_forwards_counts_and_run_time_flags(
    #[case] arg: &str,
    #[case] option: &str,
) -> Result {
    // cococo rejects every option, so its error names the one that reached it.
    let code = format!(
        r#"extern --strict cococo []; let n = 3; let flag = "x"; cococo {arg} | complete | get stderr"#
    );
    let stderr: String = test().run(code)?;
    assert_contains(format!("'{option}'"), stderr);
    Ok(())
}

// A short flag with its value attached (`cargo -Zscript`, `make -j8`) reaches the program as
// written, from `extern --strict` and through an alias too.
#[rstest]
#[case::value_flag("extern cococo [-Z: string, ...rest]; cococo -Zscript x", "-Z")]
#[case::after_a_switch(
    "extern cococo [-Z: string, --verbose(-v), ...rest]; cococo -vZscript x",
    "-v"
)]
#[case::strict_extern(
    "extern --strict cococo [-Z: string, --verbose(-v), ...rest]; cococo -vZscript x",
    "-v"
)]
#[case::alias(
    "extern cococo [-Z: string, --verbose(-v), ...rest]; alias c = cococo; c -vZscript x",
    "-v"
)]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn extern_forwards_a_short_flag_with_an_attached_value(
    #[case] code: &str,
    #[case] option: &str,
) -> Result {
    // cococo rejects every option, so its error names the one that reached it: `-v` as written,
    // not the `--verbose` that a parsed `-v` is passed on as.
    let stderr: String = test().run(format!("{code} | complete | get stderr"))?;
    assert_contains(format!("'{option}'"), stderr);
    Ok(())
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn extern_preserves_flag_value_equals_syntax() -> Result {
    let stderr: String =
        test().run("extern cococo [--help: string]; cococo --help=foo | complete | get stderr")?;
    assert_contains("unexpected argument for option '--help'", stderr);
    Ok(())
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn extern_expands_tilde_in_glob_attached_flag_value() -> Result {
    // cococo's error shows the value only for `--help`; for other options it names just the option.
    let stderr: String =
        test().run("extern cococo [--help: glob]; cococo --help=~/x | complete | get stderr")?;
    assert_contains("unexpected argument for option '--help'", &stderr);
    assert_contains_not("~/x", stderr);
    Ok(())
}

#[test]
fn strict_extern_checks_the_type_of_an_attached_value() -> Result {
    let err = test()
        .run("extern --strict foo [-j: int, ...rest]; foo -jabc")
        .expect_parse_error()?;
    assert_matches!(err, ParseError::Expected(expected, _) if expected == "int");
    Ok(())
}

#[test]
fn strict_extern_rejects_an_unknown_flag_before_an_attached_value() -> Result {
    let err = test()
        .run("extern --strict foo [-Z: string]; foo -xZscript")
        .expect_parse_error()?;
    assert_matches!(err, ParseError::UnknownFlag(_, flag, _, _) if flag == "-x");
    Ok(())
}

#[rstest]
#[case::extern_("extern foo [--x: string]; foo --x (ls --bogus) hello")]
#[case::strict_extern("extern --strict foo [--x: string]; foo --x (ls --bogus) hello")]
#[case::def_wrapped("def --wrapped foo [--x: string, ...rest] {}; foo --x (ls --bogus) hello")]
fn unknown_flag_in_flag_value_is_reported(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::UnknownFlag(command, flag, _, _) if command == "ls" && flag == "bogus"
    );
    Ok(())
}

#[rstest]
#[case::short("-f null")]
#[case::long("--format null")]
#[case::equals("--format=null")]
fn known_external_does_not_omit_bare_null_flag_value(#[case] flag: &str) -> Result {
    for command in ["foo", "a"] {
        let err = test()
            .run(format!(
                "extern foo [--format (-f): string, ...rest]; alias a = foo; {command} {flag} -"
            ))
            .expect_parse_error()?;
        assert_matches!(
            err,
            ParseError::ExpectedWithStringMsg(expected, _) if expected == "string"
        );
    }
    Ok(())
}

// https://github.com/nushell/nushell/issues/11335
// An extern that takes the name `run-external` used to be the declaration every
// external call dispatched to, so the next external call recursed until the stack overflowed.
#[test]
#[deps(TESTBIN_COCOCO)]
fn extern_named_run_external_does_not_recurse_into_caret_call() -> Result {
    test()
        .run(r#"extern run-external ["ls"]; ^cococo from-caret"#)
        .expect_value_eq("from-caret")
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn extern_named_run_external_does_not_recurse_into_known_extern() -> Result {
    test()
        .run("extern run-external []; extern cococo []; cococo from-known")
        .expect_value_eq("from-known")
}

#[test]
fn custom_run_external_still_replaces_the_builtin() -> Result {
    test()
        .run(r#"def run-external [...rest] { "custom" }; ^cococo"#)
        .expect_value_eq("custom")
}

#[test]
fn calling_extern_named_run_external_is_a_missing_program() -> Result {
    let err = test()
        .run("extern run-external []; run-external")
        .expect_shell_error()?;
    match err {
        ShellError::ExternalCommand { label, .. } => {
            assert_contains("run-external", &label);
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn known_external_alias_omits_parenthesized_null_flag_value() -> Result {
    test()
        .run(
            "extern cococo [--format (-f): string, ...rest]; alias a = cococo; a --format=(null) -",
        )
        .expect_value_eq("-")
}
