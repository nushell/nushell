use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn def_with_trailing_comma() -> Result {
    test()
        .run("def test-command [ foo: int, ] { $foo }; test-command 1")
        .expect_value_eq(1)
}

#[rstest]
#[case::command(
    indoc::indoc! {"
        #My echo
        export def e [arg] {echo $arg}
    "},
    "My echo"
)]
#[case::parameter(
    indoc::indoc! {"
        export def e [
        param:string #My cool attractive param
        ] {echo $param};
    "},
    "My cool attractive param"
)]
fn def_help_includes_comments(
    #[ignore] playground: Playground,
    #[case] fixture: &str,
    #[case] expected: &str,
) -> Result {
    playground.file("def_test", fixture)?;

    let actual: String = test()
        .cwd(playground.path())
        .run("use def_test e; help e")?;
    assert_contains(expected, actual);
    Ok(())
}

#[rstest]
#[case::bracket_after_name("def test-command[] {}", "no space")]
#[case::paren_after_name("def --env test-command() {}", "no space")]
#[case::multiple_short_flags(
    "def test-command [ --long(-l)(-o) ] {}",
    "only one short flag alternative"
)]
#[case::comma_before_alternative_short_flag(
    "def test-command [ --long, (-l) ] {}",
    "parameter or flag"
)]
#[case::comma_before_equals("def test-command [ foo, = 1 ] {}", "parameter or flag")]
#[case::colon_before_equals("def test-command [ foo: = 1 ] {}", "type")]
#[case::comma_before_colon("def test-command [ foo, : int ] {}", "parameter or flag")]
#[case::multiple_colons("def test-command [ foo::int ] {}", "type")]
#[case::multiple_types("def test-command [ foo:int:string ] {}", "parameter or flag")]
#[case::trailing_colon("def test-command [ foo: int: ] {}", "parameter or flag")]
#[case::trailing_default_value("def test-command [ foo: int = ] {}", "default value")]
#[case::multiple_commas("def test-command [ foo,,bar ] {}", "parameter or flag")]
fn def_syntax_errors(#[case] code: &str, #[case] expected: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    match err {
        ParseError::Expected(got, _) => assert_eq!(expected, got),
        ParseError::ExpectedWithStringMsg(got, _) => assert_eq!(expected, got),
        ParseError::InternalError(got, _) => assert_contains(expected, got),
        got => assert_contains(expected, got.to_string()),
    }
    Ok(())
}

#[rstest]
#[case::numeric("1234")]
#[case::filesize_like("5gib")]
#[case::caret("^foo")]
fn def_fails_with_invalid_name(#[case] alias: &str) -> Result {
    let code = format!("def {alias} = echo 'test'");
    let err = test().run(code).expect_parse_error()?;
    assert!(matches!(err, ParseError::CommandDefNotValid(_)));
    Ok(())
}

#[rstest]
#[case::direct("def --env comp [] { [] }; def target [arg: string@comp] {}")]
#[case::through_alias("def --env comp [] { [] }; alias c = comp; def target [arg: string@c] {}")]
#[case::defined_after("def target [arg: string@comp] {}; def --env comp [] { [] }")]
#[case::complete_attribute("def --env comp [] { [] }\n@complete comp\ndef target [...args] {}")]
fn def_rejects_env_completer(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert!(
        matches!(err, ParseError::IncorrectValue(_, _, ref help) if help.contains("def --env")),
        "unexpected parse error: {err:?}"
    );
    Ok(())
}

#[track_caller]
fn assert_name_is_keyword_command(err: &ParseError, name: &str) {
    assert!(
        matches!(err, ParseError::NameIsKeyword(keyword, kind, _) if keyword == name && kind == "command"),
        "expected NameIsKeyword command for `{name}`, got {err:?}"
    );
}

#[test]
fn def_fails_with_all_single_word_keyword_names() -> Result {
    // Driven by the canonical keyword tables so new keywords stay covered.
    for name in nu_parser::single_word_parser_keywords() {
        let code = format!("def {name} [] {{}}");
        let err = test().run(code).expect_parse_error()?;
        assert_name_is_keyword_command(&err, name);
    }
    Ok(())
}

#[test]
fn def_keyword_name_does_not_panic_on_subsequent_parse() -> Result {
    // Regression for the original panic: defining a command named `def` used to
    // shadow the keyword, then re-parsing incomplete `def` input (REPL / `ast`)
    // hit `expect("def call already checked")`. Shadowing is now rejected first.
    let err = test()
        .run(r#"def def [] {}; ast "def""#)
        .expect_parse_error()?;
    assert_name_is_keyword_command(&err, "def");
    Ok(())
}

/// `def --help` only shows the help of `def`. It defines nothing, so the name isn't a command
/// afterwards (a call to it used to reach the predeclaration `def` makes, and panic).
#[rstest]
#[case::flag_first("def --help foo [] { 1 }; foo")]
#[case::flag_last("def foo [] { 1 } --help; foo")]
#[case::in_module(
    "module m { export def --help foo [] { 1 }; export def bar [] { foo } }; use m bar; bar"
)]
fn def_help_defines_nothing(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::external_command")
}

/// A call parsed before `def --help` declined to define its name still resolves to the name's
/// predeclaration; running that is an error, not a panic.
#[test]
fn running_a_predeclaration_is_an_error() -> Result {
    test()
        .run("def bar [] { foo }; def --help foo [] { 1 }; bar")
        .expect_error_code_eq("nu::shell::nushell_failed_spanned")
}

#[test]
fn export_def_fails_with_keyword_name() -> Result {
    let err = test()
        .run("module m { export def def [] {} }")
        .expect_parse_error()?;
    assert_name_is_keyword_command(&err, "def");
    Ok(())
}

#[test]
fn extern_fails_with_keyword_name() -> Result {
    let err = test().run("extern def []").expect_parse_error()?;
    assert_name_is_keyword_command(&err, "def");
    Ok(())
}

#[test]
fn non_keyword_command_names_are_still_allowed() -> Result {
    // Built-in *commands* (not parser keywords) may still be shadowed.
    test()
        .run("def ls [] { 'shadowed' }; ls")
        .expect_value_eq("shadowed")
}

#[rstest]
#[case::typed(
    indoc::indoc! {"
        def e [
        param: list
        ] {echo $param};
    "},
    "source def_test; e [one]"
)]
#[case::default(
    indoc::indoc! {"
        def f [
        param: list = [one]
        ] {echo $param};
    "},
    "source def_test; f"
)]
fn def_with_list(
    #[ignore] playground: Playground,
    #[case] fixture: &str,
    #[case] code: &str,
) -> Result {
    playground.file("def_test", fixture)?;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(["one"])
}

#[test]
fn def_with_paren_params() -> Result {
    test()
        .run("def foo (x: int, y: int) { $x + $y }; foo 1 2")
        .expect_value_eq(3)
}

#[rstest]
#[case::positional("def foo [x: any = null] { $x }; foo 1")]
#[case::flag("def foo [--x: any = null] { $x }; foo --x 1")]
fn def_default_value_shouldnt_restrict_explicit_type(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq(1)
}

#[rstest]
#[case::positional("def foo [x = 3] { $x }; foo 3.0")]
#[case::flag("def foo2 [--x = 3] { $x }; foo2 --x 3.0")]
fn def_default_value_should_restrict_implicit_type(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::parser::parse_mismatch")
}

#[test]
fn def_with_built_in_custom_value_types() -> Result {
    // `semver` is a custom type declared by built-in commands (e.g. `semver bump`) rather than by
    // a plugin, so it should resolve in signatures without any plugin loaded
    test()
        .run(
            "def f [v: semver]: semver -> semver { $v }
             '1.0.0' | into semver | f ('1.2.3' | into semver) | to text",
        )
        .expect_value_eq("1.2.3")
}

#[test]
fn def_custom_value_type_across_predeclared_defs() -> Result {
    // `semver` is first looked up while both defs are only predeclared, then parsing each def
    // replaces its signature, and the type has to keep resolving in the later def
    test()
        .run(
            "def f [v: semver]: nothing -> list<semver> { [$v] }
             def g []: list<semver> -> semver { first }
             f ('1.2.3' | into semver) | g | to text",
        )
        .expect_value_eq("1.2.3")
}

#[test]
fn def_wrapped_with_block() -> Result {
    test()
        .run("def --wrapped foo [...rest] { $rest | str join ',' }; foo --bar baz -- -q -u -x")
        .expect_value_eq("--bar,baz,--,-q,-u,-x")
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn def_wrapped_from_module() -> Result {
    let code = "
        module spam {
            export def --wrapped my-echo [...rest] { cococo -- ...$rest }
        }

        use spam
        spam my-echo foo -b -as -9 --abc -- -Dxmy=AKOO - bar
    ";

    test()
        .run(code)
        .expect_value_eq("foo -b -as -9 --abc -- -Dxmy=AKOO - bar")
}

#[rstest]
#[case::def_before_signature("def spam --env [] { $env.SPAM = 'spam' }; spam; $env.SPAM")]
#[case::def_before_signature_with_input_output(
    "def spam --env []: nothing -> nothing { $env.SPAM = 'spam' }; spam; $env.SPAM"
)]
#[case::export_def_before_signature(
    "export def spam --env [] { $env.SPAM = 'spam' }; spam; $env.SPAM"
)]
#[case::export_def_before_signature_with_input_output(
    "export def spam --env []: nothing -> nothing { $env.SPAM = 'spam' }; spam; $env.SPAM"
)]
fn cursed_env_flag_positions(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq("spam")
}

#[rstest]
#[case::after_signature("def spam [] --env { $env.SPAM = 'spam' }; spam; $env.SPAM")]
#[case::after_block("def spam [] { $env.SPAM = 'spam' } --env; spam; $env.SPAM")]
#[case::after_block_with_input_output(
    "def spam []: nothing -> nothing { $env.SPAM = 'spam' } --env; spam; $env.SPAM"
)]
#[case::export_after_signature("export def spam [] --env { $env.SPAM = 'spam' }; spam; $env.SPAM")]
#[case::export_after_block("export def spam [] { $env.SPAM = 'spam' } --env; spam; $env.SPAM")]
#[case::export_after_block_with_input_output(
    "export def spam []: nothing -> nothing { $env.SPAM = 'spam' } --env; spam; $env.SPAM"
)]
#[ignore = "TODO: Investigate why it's not working, it might be the signature parsing"]
fn cursed_env_flag_positions_after_signature_or_block(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq("spam")
}

#[rstest]
#[case::before_signature("def spam --wrapped [...rest] { $rest.0 }; spam --foo")]
#[case::before_signature_with_input_output(
    "def spam --wrapped [...rest]: nothing -> nothing { $rest.0 }; spam --foo"
)]
fn def_cursed_wrapped_flag_positions(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq("--foo")
}

#[rstest]
#[case::after_signature("def spam [...rest] --wrapped { $rest.0 }; spam --foo")]
#[case::after_block("def spam [...rest] { $rest.0 } --wrapped; spam --foo")]
#[case::after_block_with_input_output(
    "def spam [...rest]: nothing -> nothing { $rest.0 } --wrapped; spam --foo"
)]
#[ignore = "TODO: Investigate why it's not working, it might be the signature parsing"]
fn def_cursed_wrapped_flag_positions_after_signature_or_block(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq("--foo")
}

#[test]
fn def_wrapped_missing_rest_error() -> Result {
    test()
        .run("def --wrapped spam [] {}")
        .expect_error_code_eq("nu::parser::missing_positional")
}

#[test]
fn def_wrapped_wrong_rest_type_error() -> Result {
    let err = test()
        .run("def --wrapped spam [...eggs: list<string>] { $eggs }")
        .expect_parse_error()?;

    let ParseError::TypeMismatchHelp(_, _, _, help) = err else {
        panic!("expected TypeMismatchHelp parse error");
    };
    assert_contains("of ...eggs to 'string'", help);
    Ok(())
}

#[test]
fn def_env_wrapped() -> Result {
    test()
        .run("def --env --wrapped spam [...eggs: string] { $env.SPAM = $eggs.0 }; spam bacon; $env.SPAM")
        .expect_value_eq("bacon")
}

#[test]
fn def_env_wrapped_no_help() -> Result {
    test()
        .run("def --wrapped foo [...rest] { echo $rest }; foo -h")
        .expect_value_eq(["-h"])
}

#[rstest]
#[case::double_quoted(
    r#"def --wrapped foo [...rest] { $rest.0 }; foo expression="releases/4.x.x""#
)]
#[case::single_quoted("def --wrapped foo [...rest] { $rest.0 }; foo expression='releases/4.x.x'")]
fn def_wrapped_untyped_rest_strips_quoted_equals_value(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_value_eq("expression=releases/4.x.x")
}

#[rstest]
#[case::direct("def --wrapped foo [...rest] { $rest | get 0 }; foo ~")]
#[case::external("def --wrapped foo [...rest] { cococo ...$rest }; foo ~")]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn def_wrapped_untyped_rest_expands_tilde(#[case] code: &str) -> Result {
    let expected: String = test().run("'~' | path expand")?;
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::double_quoted_equals(
    r#"def --wrapped foo [...rest: string] { $rest.0 }; foo --base="releases/4.x.x""#,
    r#"--base="releases/4.x.x""#
)]
#[case::tilde("def --wrapped foo [...rest: string] { $rest.0 }; foo ~", "~")]
fn def_wrapped_explicit_string_rest_keeps_literal(
    #[case] code: &str,
    #[case] expected: &str,
) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::bare_word(
    "def --wrapped foo [...rest] { $rest.0 | describe }; foo test",
    "string"
)]
#[case::multiple_bare_words(
    "def --wrapped foo [...rest] { $rest.2 | describe }; foo a b c",
    "string"
)]
#[case::glob_pattern("def --wrapped foo [...rest] { $rest.0 | describe }; foo *.rs", "glob")]
fn def_wrapped_untyped_rest_describes_arguments(
    #[case] code: &str,
    #[case] expected: &str,
) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn def_wrapped_dynamic_percent_builtin_preserves_no_arg_defaults(playground: Playground) -> Result {
    playground.empty_file("probe.txt")?;

    test()
            .cwd(playground.path())
            .run("export def --wrapped builtin [arg1, ...args] { %($arg1) ...$args }; let direct = (ls | where name =~ 'probe.txt' | length); let wrapped = (builtin ls | where name =~ 'probe.txt' | length); [$direct $wrapped]")
            .expect_value_eq([1, 1])
}

#[rstest]
#[case::def(
    "def bar [] { let x = 1; ($x | foo) }; def foo [] { foo }",
    "
        def recursive [c: int] {
            if ($c == 0) { return }
            if ($c mod 2 > 0) {
                $in | recursive ($c - 1)
            } else {
                recursive ($c - 1)
            }
        }
    "
)]
#[case::export_def(
    "export def bar [] { let x = 1; ($x | foo) }; export def foo [] { foo }",
    "
        export def recursive [c: int] {
            if ($c == 0) { return }
            if ($c mod 2 > 0) {
                $in | recursive ($c - 1)
            } else {
                recursive ($c - 1)
            }
        }
    "
)]
fn recursive_func_should_compile(#[case] first_code: &str, #[case] recursive_code: &str) -> Result {
    let (): () = test().run(first_code)?;
    let (): () = test().run(recursive_code)?;

    Ok(())
}

#[rstest]
#[case::if_with_else(r#"def f []: nothing -> int { if true { "abc" } else { "def" } }"#)]
#[case::if_without_else(r#"def f []: nothing -> int { if true { "abc" } }"#)]
#[case::if_parenthesized(r#"def f []: nothing -> int { (if true { "abc" } else { "def" }) }"#)]
fn def_body_if_output_type_is_checked(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert!(matches!(err, ParseError::OutputMismatch(..)), "{err:?}");
    Ok(())
}

#[test]
fn def_body_if_output_matches_return_type() -> Result {
    test()
        .run("def f []: nothing -> int { if true { 1 } else { 2 } }; f")
        .expect_value_eq(1)
}

#[rstest]
#[case::if_with_else(
    "def pick [k]: nothing -> nothing { if $k == a { error make {msg: a} } else { error make {msg: b} } }"
)]
#[case::match_keyword(
    "def pick [k]: nothing -> nothing { match $k { a => { error make {msg: a} }, _ => { error make {msg: b} } } }"
)]
fn def_body_error_make_branches_parse(#[case] code: &str) -> Result {
    let (): () = test().run(code)?;
    Ok(())
}

#[rstest]
#[case::top_level(
    r#"def f []: nothing -> int { return "a" }"#,
    "int",
    "string",
    r#""a""#
)]
#[case::bare_return("def f []: nothing -> int { return }", "int", "nothing", "return")]
#[case::in_if(
    r#"def f [x: bool]: nothing -> int { if $x { return "a" }; 1 }"#,
    "int",
    "string",
    r#""a""#
)]
#[case::in_match(
    r#"def f [x: int]: nothing -> int { match $x { 1 => { return "a" }, _ => 2 } }"#,
    "int",
    "string",
    r#""a""#
)]
#[case::in_try_catch(
    r#"def f []: nothing -> int { try { 1 } catch { return "a" } }"#,
    "int",
    "string",
    r#""a""#
)]
#[case::in_try_block(
    r#"def f []: nothing -> int { try { return "a" }; 1 }"#,
    "int",
    "string",
    r#""a""#
)]
#[case::multi_output(
    "def f []: [nothing -> int, nothing -> string] { return true }",
    "int or string",
    "bool",
    "true"
)]
fn def_body_return_output_mismatch(
    #[case] code: &str,
    #[case] expected: &str,
    #[case] actual: &str,
    #[case] span_text: &str,
) -> Result {
    let mut tester = test();
    let base = tester.engine_state.next_span_start();
    let err = tester.run(code).expect_parse_error()?;
    let ParseError::OutputMismatch(got_expected, got_actual, span) = err else {
        panic!("expected OutputMismatch, got {err:?}");
    };
    assert_eq!(got_expected, expected);
    assert_eq!(got_actual, actual);
    assert_eq!(&code[span.start - base..span.end - base], span_text);
    Ok(())
}

#[rstest]
#[case::matching_value("def f []: nothing -> int { return 1 }; f", 1)]
#[case::multi_output(
    r#"def f [x: bool]: [nothing -> int, nothing -> string] { if $x { return 1 }; "a" }; f true"#,
    1
)]
#[case::nested_closure_return(
    r#"def f []: nothing -> int { [1] | each { return "a" } | ignore; 1 }; f"#,
    1
)]
#[case::nested_def_return(
    r#"def f []: nothing -> int { def inner []: nothing -> string { return "a" }; 1 }; f"#,
    1
)]
#[case::return_error_make(
    r#"def f []: nothing -> int { if false { return (error make { msg: "boom" }) }; 1 }; f"#,
    1
)]
fn def_body_valid_return(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn def_body_bare_return_matches_nothing() -> Result {
    let (): () = test().run("def f [x: bool]: nothing -> nothing { if $x { return } }; f true")?;
    Ok(())
}

#[rstest]
#[case::oneof("oneof<string@baz>", "string@baz")]
#[case::oneof_with_more_types("oneof<string@baz, int>", "string@baz")]
#[case::list("list<string@baz>", "string@baz")]
#[case::nested_oneof("oneof<list<string>@baz>", "list<string>@baz")]
#[case::nested_list("list<list<string>@baz>", "list<string>@baz")]
#[case::nested_record("record<a: list<string>@baz>", "list<string>@baz")]
#[case::quoted_key_with_gt("record<\"x>y\": string@baz>", "string@baz")]
fn completer_inside_generic_type_is_reported(#[case] ty: &str, #[case] at: &str) -> Result {
    // https://github.com/nushell/nushell/issues/16773
    let code = format!("def baz [] {{ [] }}; def foo [bar: {ty}] {{ $bar }}");
    let mut tester = test();
    let base = tester.engine_state.next_span_start();
    let err = tester.run(&code).expect_parse_error()?;
    let ParseError::LabeledErrorWithHelp {
        error, label, span, ..
    } = err
    else {
        panic!("expected a LabeledErrorWithHelp, got {err:?}");
    };
    assert_eq!(error, "Unexpected custom completer in type spec");
    assert_eq!(
        label,
        "Type specifications do not support custom completers"
    );
    assert_eq!(&code[span.start - base..span.end - base], at);
    Ok(())
}

#[rstest]
#[case::quoted_key("recrod<\"a@b\": string>")]
#[case::comment("recrod<\n  a: string # see @x\n>")]
fn at_inside_unknown_type_reports_unknown_type(#[case] ty: &str) -> Result {
    let code = format!("def foo [bar: {ty}] {{ $bar }}");
    let err = test().run(code).expect_parse_error()?;
    assert!(
        matches!(err, ParseError::UnknownType(_)),
        "expected UnknownType, got {err:?}"
    );
    Ok(())
}

#[test]
fn at_inside_type_alias_params_reports_alias_error() -> Result {
    let code = r#"type T = string; def foo [bar: T<"a@b">] { $bar }"#;
    let err = test().run(code).expect_parse_error()?;
    assert!(
        matches!(err, ParseError::TypeAliasWithParams(..)),
        "expected TypeAliasWithParams, got {err:?}"
    );
    Ok(())
}

#[rstest]
#[case::oneof("oneof<string, int>@baz", "1", "1")]
#[case::list("list<string>@baz", "[x]", "[x]")]
#[case::record("record<a: string>@baz", "{a: x}", "{a: x}")]
#[case::quoted_key("record<\"a<b\": string>@baz", "{\"a<b\": x}", "{a<b: x}")]
#[case::comment(
    "record<\n  retries: int # must be <= 10\n>@baz",
    "{retries: 1}",
    "{retries: 1}"
)]
#[case::at_in_quoted_key("record<\"a@b\": string>", "{\"a@b\": x}", "{a@b: x}")]
fn completer_after_generic_type_is_accepted(
    #[case] ty: &str,
    #[case] arg: &str,
    #[case] expected: &str,
) -> Result {
    let code = format!("def baz [] {{ [] }}; def foo [bar: {ty}] {{ $bar | to nuon }}; foo {arg}");
    test().run(code).expect_value_eq(expected)
}

#[test]
fn completer_after_generic_type_is_attached() -> Result {
    let code = "
        def baz [] { [] }
        def foo [bar: oneof<string, int>@baz] {}
        scope commands | where name == foo | get 0.signatures | values | flatten
        | where parameter_name == bar | get 0.completion
    ";
    test().run(code).expect_value_eq("baz")
}

#[test]
fn def_parameter_cant_be_pattern() -> Result {
    let err = test().run("def f [{$a}] { $a }").expect_parse_error()?;
    assert_contains("A command's parameter can't be a pattern", err.to_string());
    Ok(())
}
