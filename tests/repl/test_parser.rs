use pretty_assertions::assert_matches;
use rstest::rstest;

use nu_experimental::{CELL_PATH_TYPES, ENFORCE_RUNTIME_ANNOTATIONS};
use nu_protocol::{
    ParseError, ShellError, Type,
    ast::{Comparison, Operator},
};
use nu_test_support::prelude::*;

#[test]
fn env_shorthand() -> Result {
    test()
        .run("FOO=BAR if false { 3 } else { 4 }")
        .expect_value_eq(4)
}

#[test]
fn subcommand() -> Result {
    test()
        .run(r#"def foo [] {}; def "foo bar" [] {3}; foo bar"#)
        .expect_value_eq(3)
}

#[test]
fn alias_1() -> Result {
    test()
        .run("def foo [$x] { $x + 10 }; alias f = foo; f 100")
        .expect_value_eq(110)
}

#[test]
fn ints_with_underscores() -> Result {
    test()
        .run("1_0000_0000_0000 + 10")
        .expect_value_eq(1_000_000_000_010_i64)
}

#[test]
#[expect(clippy::approx_constant, reason = "easier to reason this way")]
fn floats_with_underscores() -> Result {
    test()
        .run("3.1415_9265_3589_793 * 2")
        .expect_value_eq(6.283185307179586)
}

#[test]
fn bin_ints_with_underscores() -> Result {
    test().run("0b_10100_11101_10010").expect_value_eq(21426)
}

#[test]
fn oct_ints_with_underscores() -> Result {
    test()
        .run("0o2443_6442_7652_0044")
        .expect_value_eq(90_422_533_333_028_i64)
}

#[test]
fn hex_ints_with_underscores() -> Result {
    test().run("0x68__9d__6a").expect_value_eq(6_856_042)
}

/// A sign may come before a radix prefix, as it may before a decimal number.
#[rstest]
#[case::negative_hex("-0x10", -16)]
#[case::positive_binary("+0b11", 3)]
#[case::negative_octal("-0o17", -15)]
#[case::smallest_int("-0x8000000000000000", i64::MIN)]
// Hex digits that spell a filesize unit (`b`, `eb`) are still hex.
#[case::negative_hex_ending_in_b("-0x1b", -27)]
#[case::positive_hex_ending_in_eb("+0xeb", 235)]
fn signed_radix_ints(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

/// An int literal that doesn't fit in 64 bits is an error, not a float that lost precision.
#[rstest]
#[case::decimal("9223372036854775808")]
#[case::negative("-9223372036854775809")]
#[case::in_list("[9223372036854775808]")]
#[case::hex("0x10000000000000000")]
#[case::positive_hex("+0x8000000000000000")]
#[case::range_end("let r = 1..99999999999999999999")]
fn out_of_range_int_literal(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(err, ParseError::InvalidLiteral(msg, ..) if msg.contains("too large"));
    Ok(())
}

/// A word with bad radix digits isn't a number literal, so it can name a command.
#[test]
fn radix_like_command_name() -> Result {
    test()
        .run(r#"def 0xdump [] { "ran" }; 0xdump"#)
        .expect_value_eq("ran")
}

/// Written as a float, a number past the int range is still a float.
#[test]
fn large_float_literal() -> Result {
    test()
        .run("9223372036854775808.0")
        .expect_value_eq(2f64.powi(63))
}

/// The special floats are spelled `inf`, `nan` or `NaN` (what `to nuon` writes). Other
/// spellings that Rust would accept are bare words.
#[rstest]
#[case::inf("[inf -inf] | describe", "list<float>")]
#[case::nan("[nan NaN] | describe", "list<float>")]
#[case::upper_case("[INF NAN] | describe", "list<string>")]
#[case::infinity("[Infinity] | describe", "list<string>")]
#[case::underscores("[i_n_f n_an] | describe", "list<string>")]
#[case::name("{name: Nan} | get name | describe", "string")]
fn special_float_names(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn alias_2() -> Result {
    test()
        .run("def foo [$x $y] { $x + $y + 10 }; alias f = foo 33; f 100")
        .expect_value_eq(143)
}

#[test]
fn alias_2_multi_word() -> Result {
    test()
        .run(r#"def "foo bar" [$x $y] { $x + $y + 10 }; alias f = foo bar 33; f 100"#)
        .expect_value_eq(143)
}

#[ignore = "TODO: Allow alias to alias existing command with the same name"]
#[test]
fn alias_recursion() -> Result {
    let _: Value = test().run("alias ls = ls -a; ls")?;
    Ok(())
}

#[test]
fn block_param1() -> Result {
    test()
        .run("[3] | each { |it| $it + 10 } | get 0")
        .expect_value_eq(13)
}

#[test]
fn block_param2() -> Result {
    test()
        .run("[3] | each { |y| $y + 10 } | get 0")
        .expect_value_eq(13)
}

#[test]
fn block_param3_list_iteration() -> Result {
    test()
        .run("[1,2,3] | each { |it| $it + 10 } | get 1")
        .expect_value_eq(12)
}

#[test]
fn block_param4_list_iteration() -> Result {
    test()
        .run("[1,2,3] | each { |y| $y + 10 } | get 2")
        .expect_value_eq(13)
}

#[test]
fn range_iteration1() -> Result {
    test()
        .run("1..4 | each { |y| $y + 10 } | get 0")
        .expect_value_eq(11)
}

#[test]
fn range_iteration2() -> Result {
    test()
        .run("1..4 | reverse | each { |y| $y + 100 } | get 3")
        .expect_value_eq(101)
}

#[test]
fn range_ends_with_duration_suffix_variable_name() -> Result {
    test()
        .run("let runs = 10; 1..$runs | math sum")
        .expect_value_eq(55)
}

#[test]
fn range_ends_with_filesize_suffix_variable_name() -> Result {
    test()
        .run("let sizekb = 10; 1..$sizekb | math sum")
        .expect_value_eq(55)
}

#[test]
fn simple_value_iteration() -> Result {
    test().run("4 | each { |it| $it + 10 }").expect_value_eq(14)
}

#[test]
fn comment_multiline() -> Result {
    let code = "
        def foo [] {
            let x = 1 + 2 # comment
            let y = 3 + 4 # another comment
            $x + $y
        }; foo
    ";

    test().run(code).expect_value_eq(10)
}

#[test]
fn comment_skipping_1() -> Result {
    let code = "
        let x = {
            y: 20
            # foo
        }; $x.y
    ";

    test().run(code).expect_value_eq(20)
}

#[test]
fn comment_skipping_2() -> Result {
    let code = "
        let x = {
            y: 20
            # foo
            z: 40
        }; $x.z
    ";

    test().run(code).expect_value_eq(40)
}

#[test]
fn comment_skipping_in_pipeline_1() -> Result {
    let code = "
        [1,2,3] | #comment
        each { |$it| $it + 2 } | # foo
        math sum #bar
    ";

    test().run(code).expect_value_eq(12)
}

#[test]
fn comment_skipping_in_pipeline_2() -> Result {
    let code = "
        [1,2,3] #comment
        | #comment2
        each { |$it| $it + 2 } #foo
        | # bar
        math sum #baz
    ";

    test().run(code).expect_value_eq(12)
}

#[test]
fn comment_skipping_in_pipeline_3() -> Result {
    let code = "
        [1,2,3] | #comment
        #comment2
        each { |$it| $it + 2 } #foo
        | # bar
        #baz
        math sum #foobar
    ";

    test().run(code).expect_value_eq(12)
}

#[rstest]
#[case::same_line("{ # comment\n |x| $x + 1 }")]
#[case::own_line("{\n  # comment\n  # another\n\n  |x|\n  $x + 1\n}")]
#[case::with_a_pipe("{ # |y| $y\n |x| $x + 1 }")]
#[case::no_params("{ # comment\n || $in + 1 }")]
#[nu_test_support::test]
fn comment_before_the_parameters(#[case] closure: &str) -> Result {
    test().run(format!("5 | do {closure} 5")).expect_value_eq(6)
}

#[test]
fn still_string_if_hashtag_is_middle_of_string() -> Result {
    test()
        .run("echo test#testing")
        .expect_value_eq("test#testing")
}

#[test]
fn non_comment_hashtag_in_comment_does_not_stop_comment() -> Result {
    test()
        .run("# command_bar_text: { fg: '#C4C9C6' },")
        .expect_value_eq(())
}

#[test]
fn non_comment_hashtag_in_comment_does_not_stop_comment_in_block() -> Result {
    let code = "
        {
            explore: {
                # command_bar_text: { fg: '#C4C9C6' },
            }
        } | get explore | is-empty
    ";

    test().run(code).expect_value_eq(true)
}

#[test]
fn still_string_if_hashtag_is_middle_of_string_inside_each() -> Result {
    test()
        .run("1..1 | each {echo test#testing } | get 0")
        .expect_value_eq("test#testing")
}

#[test]
fn still_string_if_hashtag_is_middle_of_string_inside_each_also_with_dot() -> Result {
    test()
        .run("1..1 | each {echo '.#testing' } | get 0")
        .expect_value_eq(".#testing")
}

#[test]
fn bad_var_name() -> Result {
    let err = test().run(r#"let $"foo bar" = 4"#).expect_parse_error()?;
    assert_matches!(err, ParseError::VariableNotValid(_));
    Ok(())
}

#[test]
fn bad_var_name2() -> Result {
    let err = test().run("let $foo-bar = 4").expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::InvalidVariableName(_, label, _)
            if label == "`-` is not allowed in a variable name"
    );

    let err = test().run("foo-bar=4 true").expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::ExternalCommand { label, .. } if label == "Command `foo-bar=4` not found"
    );
    Ok(())
}

#[test]
fn bad_var_name3() -> Result {
    let err = test().run("let $=foo = 4").expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::InvalidVariableName(_, label, _)
            if label == "`=` is not allowed in a variable name"
    );

    let err = test().run("=foo=4 true").expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::ExternalCommand { label, .. } if label == "Command `=foo=4` not found"
    );
    Ok(())
}

#[rstest]
#[case::let_assignment("let = if $", "var_name")]
#[case::mut_assignment("mut = if $", "var_name")]
#[case::const_assignment("const = if $", "const_name")]
#[case::piped_let_assignment("let = 'foo' | $in; $x | describe", "var_name")]
#[case::piped_mut_assignment("mut = 'foo' | $in; $x | describe", "var_name")]
fn assignment_with_no_var(#[case] code: &str, #[case] expected_name: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(err, ParseError::MissingPositional(name, _, _) if name == expected_name);
    Ok(())
}

// Test for https://github.com/nushell/nushell/issues/9072
#[rstest]
#[case::five_params("def a [b: bool, c: bool, d: float, e: float, f: float] {}; a true true 1 1")]
#[case::six_params(
    "def a [b: bool, c: bool, d: float, e: float, f: float, g: float] {}; a true true 1 1"
)]
#[case::seven_params(
    "def a [b: bool, c: bool, d: float, e: float, f: float, g: float, h: float] {}; a true true 1 1"
)]
fn too_few_arguments(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(err, ParseError::MissingPositional(name, _, _) if name == "f");
    Ok(())
}

#[test]
fn long_flag() -> Result {
    test()
        .run("([a, b, c] | enumerate | each --keep-empty { |e| if $e.index != 1 { 100 }}).1")
        .expect_value_eq(())
}

#[test]
fn for_in_missing_var_name() -> Result {
    let err = test().run("for in").expect_parse_error()?;
    assert_matches!(err, ParseError::MissingPositional(name, _, _) if name == "var_name");
    Ok(())
}

#[test]
fn multiline_pipe_in_block() -> Result {
    let code = "
        do {
            echo hello |
            str length
        }
    ";

    test().run(code).expect_value_eq(5)
}

#[test]
fn bad_short_flag() -> Result {
    let err = test()
        .run("def foo3 [-l?:int] { $l }")
        .expect_parse_error()?;
    assert_matches!(err, ParseError::Expected(expected, _) if expected == "short flag");
    Ok(())
}

#[test]
fn quotes_with_equals() -> Result {
    test()
        .run(
            r#"
                let query_prefix = "https://api.github.com/search/issues?q=repo:nushell/"
                $query_prefix
            "#,
        )
        .expect_value_eq("https://api.github.com/search/issues?q=repo:nushell/")
}

#[test]
fn string_interp_with_equals() -> Result {
    test()
        .run(
            r#"
                let query_prefix = $"https://api.github.com/search/issues?q=repo:nushell/"
                $query_prefix
            "#,
        )
        .expect_value_eq("https://api.github.com/search/issues?q=repo:nushell/")
}

#[test]
fn raw_string_with_equals() -> Result {
    test()
        .run(
            "
            let query_prefix = r#'https://api.github.com/search/issues?q=repo:nushell/'#
            $query_prefix
        ",
        )
        .expect_value_eq("https://api.github.com/search/issues?q=repo:nushell/")
}

#[test]
fn raw_string_with_hashtag() -> Result {
    test()
        .run("r##' one # two '##")
        .expect_value_eq(" one # two ")
}

#[test]
fn list_quotes_with_equals() -> Result {
    test()
        .run(r#"["https://api.github.com/search/issues?q=repo:nushell/"] | get 0"#)
        .expect_value_eq("https://api.github.com/search/issues?q=repo:nushell/")
}

#[test]
fn list_raw_string_unit_value_like() -> Result {
    test().run("[.foons] | get 0").expect_value_eq(".foons")
}

#[rstest]
#[case::key_ends_with_equals(r#"{"a=":b} | get a="#, "b")]
#[case::key_starts_with_equals(r#"{"=a":b} | get =a"#, "b")]
#[case::value_starts_with_equals(r#"{a:"=b"} | get a"#, "=b")]
#[case::value_ends_with_equals(r#"{a:"b="} | get a"#, "b=")]
#[case::second_key_starts_with_equals(r#"{a:b,"=c":d} | get =c"#, "d")]
#[case::second_key_ends_with_equals(r#"{a:b,"c=":d} | get c="#, "d")]
fn record_quotes_with_equals(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

/// A bare word record key or table column name is the string it spells, keywords and numbers
/// included.
#[test]
fn bare_word_names() -> Result {
    test()
        .run("{true: 1, null: 2, 1: 3} | columns")
        .expect_value_eq(["true", "null", "1"])?;
    test()
        .run("[[1 true 1kb]; [a b c]] | columns")
        .expect_value_eq(["1", "true", "1kb"])?;
    // Not a valid date, a negation or a number too large to be a value: still just names.
    test()
        .run("let x = 5; [[2023-02-29 -(1) -$x 99999999999999999999]; [a b c d]] | columns")
        .expect_value_eq(["2023-02-29", "-1", "-$x", "99999999999999999999"])
}

/// A field or column a literal names twice is a parse error, before anything runs.
#[rstest]
#[case::record("print before; {a: 1, a: 2}")]
#[case::table("[[a a]; [1 2]]")]
#[case::bare_and_quoted(r#"{a: 1, "a": 2}"#)]
#[case::raw_string("print before; {a: 1, r#'a'#: 2}")]
fn duplicate_literal_names(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::parser::column_defined_twice")
}

/// A key only known at runtime is still checked when the record is built.
#[test]
fn duplicate_runtime_name() -> Result {
    test()
        .run("let k = 'a'; {a: 1, $k: 2}")
        .expect_error_code_eq("nu::shell::column_defined_twice")
}

/// An extra `]` after a list is unbalanced, as an extra `}` or `)` is.
#[rstest]
#[case::list("[1 2]]")]
#[case::table("[[a]; [1]]]")]
#[case::nested("[1 [2]]]")]
fn list_extra_closing_bracket(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::parser::unbalanced_delimiter")
}

/// A word that isn't a list may have a `]` after its first bracket group closes, as glob and
/// regex classes do when they include `]` (`[]]*`, `[^]]+`).
#[rstest]
#[case::regex_class(r#""a]b[c]d" | str replace -r -a [^]]+ x"#, "x]x]x")]
#[case::string_argument("def f [x: string] { $x }; f [a]]", "[a]]")]
fn bracket_word_extra_closing_bracket(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

/// Keyword-looking bare words are still strings when the parameter is typed `string`.
#[rstest]
#[case::true_word("true")]
#[case::false_word("false")]
fn string_parameter_accepts_keyword_words(#[case] word: &str) -> Result {
    test()
        .run(format!("def f [x: string] {{ $x }}; f {word}"))
        .expect_value_eq(word)
}

#[test]
fn string_parameter_keeps_null_reserved() -> Result {
    test()
        .run("def f [x: string] { $x }; f null")
        .expect_parse_error()
        .map(|_| ())
}

#[test]
fn bool_parameter_still_accepts_true_keyword() -> Result {
    test()
        .run("def f [x: bool] { $x }; f true")
        .expect_value_eq(true)
}

#[test]
fn recursive_parse() -> Result {
    test()
        .run("def c [] { c }; echo done")
        .expect_value_eq("done")
}

#[test]
fn commands_have_description() -> Result {
    let code = "
        # This is a test
        #
        # To see if I have cool description
        def foo [] {}
        help foo
    ";

    let actual: String = test().run(code)?;
    assert_contains("cool description", actual);
    Ok(())
}

#[test]
fn param_description_continues_on_comment_only_lines() -> Result {
    test()
        .run(
            "def foo [
               x: int # first line
                      # second line
             ] {}
             scope commands | where name == foo | get 0.signatures | values | first
               | where parameter_name == x | get 0.description",
        )
        .expect_value_eq("first line\nsecond line")
}

#[test]
fn param_description_on_line_below_parameter() -> Result {
    test()
        .run(
            "def bar [
               x: int
               # describes x
             ] {}
             scope commands | where name == bar | get 0.signatures | values | first
               | where parameter_name == x | get 0.description",
        )
        .expect_value_eq("describes x")
}

#[test]
fn commands_from_crlf_source_have_short_description() -> Result {
    let code = "
        # This is a test
        #
        # To see if I have cool description
        def foo [] {}
        scope commands | where name == foo | get description.0
    ";

    test()
        .run(code.replace('\n', "\r\n"))
        .expect_value_eq("This is a test")
}

#[test]
fn commands_from_crlf_source_have_extra_description() -> Result {
    let code = "
        # This is a test
        #
        # To see if I have cool description
        def foo [] {}
        scope commands | where name == foo | get extra_description.0
    ";

    test()
        .run(code.replace('\n', "\r\n"))
        .expect_value_eq("To see if I have cool description")
}

#[rstest]
#[case::alias(
    "
        # An alias for ls
        alias foo = ls
        scope aliases | where name == foo | get description.0
    ",
    "An alias for ls"
)]
#[case::module(
    "
        # A test module
        #
        # With an extra description
        module spam {}
        scope modules | where name == spam | get description.0
    ",
    "A test module"
)]
#[case::module_extra(
    "
        # A test module
        #
        # With an extra description
        module spam {}
        scope modules | where name == spam | get extra_description.0
    ",
    "With an extra description"
)]
fn doc_comments_from_crlf_source(#[case] code: &str, #[case] expected: &str) -> Result {
    test()
        .run(code.replace('\n', "\r\n"))
        .expect_value_eq(expected)
}

#[test]
fn equals_separates_long_flag() -> Result {
    test()
        .run("'nushell' | fill --alignment right --width=10 --character='-'")
        .expect_value_eq("---nushell")
}

#[test]
fn assign_expressions() -> Result {
    test()
        .env("VENV_OLD_PATH", "Foobar")
        .env("Path", "Quux")
        .run(
            r#"
                $env.Path = if ($env | columns | "VENV_OLD_PATH" in $in) {
                    $env.VENV_OLD_PATH
                } else {
                    $env.Path
                }
                $env.Path
            "#,
        )
        .expect_value_eq("Foobar")
}

#[test]
fn assign_takes_pipeline() -> Result {
    test()
        .run("mut foo = 'bar'; $foo = $foo | str upcase | str reverse; $foo")
        .expect_value_eq("RAB")
}

#[test]
fn append_assign_takes_pipeline() -> Result {
    test()
        .run("mut foo = 'bar'; $foo ++= $foo | str upcase; $foo")
        .expect_value_eq("barBAR")
}

#[rstest]
#[case::bare("cococo")]
#[case::quoted("`cococo`")]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn assign_external_fails(#[case] external: &str) -> Result {
    let code = format!("$env.FOO = {external}");
    let err = test().run(code).expect_parse_error()?;

    match err {
        ParseError::LabeledErrorWithHelp { error, .. } => {
            assert_contains("must be explicit", error);
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[rstest]
#[case::with_caret("^cococo")]
#[case::quoted_with_caret("^`cococo`")]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn assign_external_works(#[case] external: &str) -> Result {
    let code = format!("$env.FOO = {external}; $env.FOO");
    test().run(code).expect_value_eq("cococo")
}

#[test]
fn percent_forces_builtin_command() -> Result {
    test().run("%echo ok").expect_value_eq("ok")
}

#[test]
fn percent_prefers_builtin_when_custom_shadows_name() -> Result {
    let mut tester = test();
    let () = tester.run("def ls [] { 'hi' }")?;
    tester
        .run("(%ls | describe) == 'string'")
        .expect_value_eq(false)
}

#[test]
fn percent_prefers_builtin_inside_same_name_wrapper() -> Result {
    let actual: String = test().run("def ls [] { %ls | move name --last }; ls | describe")?;
    assert_contains("table", actual);
    Ok(())
}

#[test]
fn percent_help_prefers_builtin_when_alias_shadows_name() -> Result {
    let actual: String = test().run("alias cd = echo; %cd --help")?;
    assert_contains("Change the current working directory.", actual);
    Ok(())
}

#[test]
fn help_percent_prefers_builtin_without_alias() -> Result {
    let actual: String = test().run("help %cd")?;
    assert_contains("Change the current working directory.", actual);
    Ok(())
}

#[test]
fn help_percent_prefers_builtin_when_alias_shadows_name() -> Result {
    let actual: String = test().run("alias cd = echo; help %cd")?;
    assert_contains("Change the current working directory.", actual);
    Ok(())
}

#[test]
fn help_plain_keeps_alias_resolution_behavior() -> Result {
    let actual: String = test().run("alias cd = echo; help cd")?;
    assert_contains(
        "Returns its arguments, ignoring the piped-in value.",
        actual,
    );
    Ok(())
}

#[test]
fn plain_help_keeps_alias_resolution_behavior() -> Result {
    let actual: String = test().run("alias cd = echo; cd --help")?;
    assert_contains(
        "Returns its arguments, ignoring the piped-in value.",
        actual,
    );
    Ok(())
}

#[rstest]
#[case::unknown_command("%nu --version")]
#[case::custom_command("def foo [] { 'ok' }; %foo")]
#[case::alias_to_internal("def foo [] { 'ok' }; alias bar = foo; %bar")]
#[case::alias_to_external("alias ext = ^nu --version; %ext")]
fn percent_requires_builtin(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    match err {
        ParseError::LabeledErrorWithHelp { error, .. } => {
            assert_contains("percent sigil requires a built-in command", error);
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn percent_dynamic_dispatch_with_builtin() -> Result {
    let code = "let cmd = 'echo'; %($cmd) 'hello'";
    test().run(code).expect_value_eq("hello")
}

#[test]
fn percent_dynamic_dispatch_bare_var() -> Result {
    let code = "let cmd = 'echo'; %$cmd 'hello'";
    test().run(code).expect_value_eq("hello")
}

#[test]
fn percent_dynamic_dispatch_with_paren_expr() -> Result {
    let code = "%('echo') 'world'";
    test().run(code).expect_value_eq("world")
}

#[test]
fn percent_dynamic_dispatch_with_non_builtin() -> Result {
    let code = "let cmd = 'my_nonexistent_cmd'; %($cmd)";
    let err = test().run(code).expect_error()?;
    assert_matches!(err, ShellError::CommandNotFound { .. });
    Ok(())
}

#[test]
fn percent_dynamic_dispatch_with_custom_command() -> Result {
    let code = "def custom_cmd [] { 'nope' }; let cmd = 'custom_cmd'; %($cmd)";
    let err = test().run(code).expect_error()?;
    assert_matches!(err, ShellError::CommandNotFound { .. });
    Ok(())
}

#[test]
fn percent_dynamic_dispatch_prefers_builtin_when_custom_shadows_name() -> Result {
    let code = "def echo [] { 'shadowed' }; let cmd = 'echo'; %($cmd) 'hello'";
    test().run(code).expect_value_eq("hello")
}

#[test]
fn percent_dynamic_dispatch_prefers_builtin_inside_same_name_wrapper() -> Result {
    let code = "def echo [] { 'shadowed' }; def wrapper [cmd] { %($cmd) 'hello' }; wrapper 'echo'";
    test().run(code).expect_value_eq("hello")
}

#[test]
fn percent_dynamic_dispatch_alias_to_custom_command_is_not_builtin() -> Result {
    let code = "
        def custom_cmd [] { 'shadowed' }
        alias maybe_builtin = custom_cmd
        let cmd = 'maybe_builtin'
        %($cmd)
    ";
    let err = test().run(code).expect_error()?;
    assert_matches!(err, ShellError::CommandNotFound { .. });
    Ok(())
}

#[test]
fn percent_dynamic_dispatch_with_spread_args() -> Result {
    let code = "let cmd = 'echo'; let args = ['hello' 'world']; %($cmd) ...$args";
    test().run(code).expect_value_eq(["hello", "world"])
}

#[test]
fn percent_dynamic_dispatch_with_mixed_positional_and_spread_args() -> Result {
    let code = "let cmd = 'echo'; let args = ['middle' 'end']; %($cmd) 'start' ...$args";
    test().run(code).expect_value_eq(["start", "middle", "end"])
}

#[test]
fn percent_dynamic_dispatch_rejects_list_spread_without_rest() -> Result {
    // `length ...$args` is a parse error. The dynamic form can only check at runtime, but must not
    // drop the arguments.
    let code = "let cmd = 'length'; let args = [1]; [1 2] | %($cmd) ...$args";
    let err = test().run(code).expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::Generic(err) if err.error == "Cannot spread a list into this command"
    );
    Ok(())
}

#[rstest]
#[case::long("%$cmd --reverse")]
#[case::paren_head("%($cmd) --reverse")]
#[case::short("%$cmd -r")]
#[case::short_batch("%$cmd -rn")]
#[case::inline_value("%$cmd --reverse=true")]
#[case::literal_record_spread("%$cmd ...{reverse: true}")]
// The record is checked against `sort`'s flags, not `run-internal`'s.
#[case::variable_record_spread("%$cmd ...$opts")]
fn percent_dynamic_dispatch_passes_flags(#[case] call: &str) -> Result {
    let code = format!("let cmd = 'sort'; let opts = {{reverse: true}}; [1 3 2] | {call}");
    test().run(&code).expect_value_eq([3, 2, 1])
}

#[test]
fn percent_dynamic_dispatch_switch_set_to_false() -> Result {
    let code = "let cmd = 'sort'; [1 3 2] | %$cmd --reverse=false";
    test().run(code).expect_value_eq([1, 2, 3])
}

#[rstest]
// As in a direct call, a flag that takes a value takes the next argument.
#[case::next_argument("%$cmd --width 3 --character x")]
#[case::inline_value("%$cmd --width=3 --character=x")]
fn percent_dynamic_dispatch_passes_flag_values(#[case] call: &str) -> Result {
    let code = format!("let cmd = 'fill'; 'a' | {call}");
    test().run(&code).expect_value_eq("axx")
}

#[test]
fn percent_dynamic_dispatch_end_of_options() -> Result {
    let code = "let cmd = 'echo'; %$cmd -- --foo";
    test().run(code).expect_value_eq("--foo")
}

#[rstest]
#[case::long("--help")]
#[case::short("-h")]
#[case::inline_value("--help=true")]
#[case::record_spread("...{help: true}")]
fn percent_dynamic_dispatch_shows_help(#[case] args: &str) -> Result {
    let code = format!("let cmd = 'sort'; (%$cmd {args}) == (sort --help)");
    test().run(&code).expect_value_eq(true)
}

#[rstest]
#[case::unknown_flag("sort", "--bogus", "nu::parser::unknown_flag")]
#[case::unknown_short_flag("sort", "-x", "nu::parser::unknown_flag")]
#[case::extra_positional("sort", "foo", "nu::parser::extra_positional")]
// Only a bare word is a flag, as in a direct call, so a quoted one or one in a variable is a
// positional argument.
#[case::quoted_flag("sort", r#""--reverse""#, "nu::parser::extra_positional")]
#[case::flag_in_a_variable("sort", "$flag", "nu::parser::extra_positional")]
#[case::unknown_record_key("sort", "...{bogus: true}", "nu::shell::error")]
#[case::bad_switch_value("sort", "--reverse=5", "nu::shell::cant_convert")]
#[case::missing_flag_value("fill", "--width", "nu::parser::missing_flag_param")]
#[case::missing_positional("str replace", "a", "nu::parser::missing_positional")]
// As in a direct call, `--help` shows help only once the other arguments check out.
#[case::help_with_an_extra_positional("sort", "foo --help", "nu::parser::extra_positional")]
#[case::help_with_an_unknown_flag("sort", "--help --bogus", "nu::parser::unknown_flag")]
fn percent_dynamic_dispatch_rejects_arguments_the_builtin_does_not(
    #[case] builtin: &str,
    #[case] args: &str,
    #[case] error_code: &str,
) -> Result {
    let code = format!("let cmd = '{builtin}'; let flag = '--reverse'; [1 3 2] | %$cmd {args}");
    test().run(&code).expect_error_code_eq(error_code)
}

#[test]
fn percent_dynamic_dispatch_shows_help_without_required_positionals() -> Result {
    let code = "let cmd = 'str replace'; (%$cmd --help) == (str replace --help)";
    test().run(code).expect_value_eq(true)
}

#[rstest]
#[case::literal("%$cmd ...[a b]")]
#[case::after_a_positional("%$cmd a ...[b]")]
fn percent_dynamic_dispatch_rejects_list_spread_before_required(#[case] call: &str) -> Result {
    // A list spread fills only the rest parameter, as for `run` and custom commands.
    let code = format!("let cmd = 'str replace'; 'aaa' | {call}");
    let err = test().run(&code).expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::Generic(err)
            if err.error == "Cannot spread a list before required positional arguments are provided"
    );
    Ok(())
}

#[rstest]
#[case::list_spread("let a = ['b' 'c']; run-internal echo ...$a", ["b", "c"])]
#[case::wrapped_rest(
    "def --wrapped w [...rest] { run-internal echo ...$rest }; w b c",
    ["b", "c"]
)]
// A direct call passes its arguments on as values, so a word after `run-internal`'s own `--`
// isn't a flag of the builtin.
#[case::flag_like_word("run-internal -- echo --b c", ["--b", "c"])]
fn direct_run_internal_forwards_arguments(
    #[case] code: &str,
    #[case] expected: [&str; 2],
) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn percent_dynamic_dispatch_in_wrapped_command_forwards_rest_args() -> Result {
    let code = "
        export def --wrapped builtin [arg1, ...args] { %($arg1) ...$args }
        builtin echo hello world";
    test().run(code).expect_value_eq(["hello", "world"])
}

#[test]
fn percent_dynamic_dispatch_in_wrapped_command_preserves_no_arg_builtin_defaults(
    playground: Playground,
) -> Result {
    playground.empty_file("probe.txt")?;

    let code = "
        export def --wrapped builtin [arg1, ...args] { %($arg1) ...$args }
        let direct = (ls | where name =~ 'probe.txt' | length)
        let wrapped = (builtin ls | where name =~ 'probe.txt' | length)
        [$direct $wrapped]
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq([1, 1])
}

#[rstest]
#[case::subexpression("(do {0})-str")]
#[case::closure("({|| })-str")]
#[case::ambiguous_block(r#"(if true { "T" } else { "F" })-str"#)]
#[case::spaced_subexpression("(do {0} )-str")]
#[case::spaced_closure("({|| } )-str")]
#[case::spaced_ambiguous_block(r#"(if true { "T" } else { "F" } )-str"#)]
#[case::unambiguous_block(r#"(if true { "T" })-str"#)]
fn bare_interpolation_does_not_hide_redefined_command(#[case] body: &str) -> Result {
    let mut tester = test();
    let () = tester.run(r#"def cmd [] { "fallback" }"#)?;
    let same_entry: String = tester.run(format!("def cmd [] {{ {body} }}; cmd"))?;
    let later_entry: String = tester.run("cmd")?;

    assert_ne!(same_entry, "fallback");
    assert_eq!(same_entry, later_entry);
    Ok(())
}

#[test]
fn string_interpolation_paren_test() -> Result {
    test().run(r#"$"('(')(')')""#).expect_value_eq("()")
}

#[test]
fn string_interpolation_paren_test2() -> Result {
    test().run(r#"$"('(')test(')')""#).expect_value_eq("(test)")
}

#[test]
fn string_interpolation_paren_test3() -> Result {
    test()
        .run(r#"$"('(')("test")test(')')""#)
        .expect_value_eq("(testtest)")
}

#[test]
fn string_interpolation_escaping() -> Result {
    test()
        .run(r#"$"hello\nworld" | lines | length"#)
        .expect_value_eq(2)
}

#[test]
fn capture_multiple_commands() -> Result {
    let code = "
        let CONST_A = 'Hello'

        def 'say-hi' [] {
            echo (call-me)
        }

        def 'call-me' [] {
            echo $CONST_A
        }

        [(say-hi) (call-me)] | str join

    ";

    test().run(code).expect_value_eq("HelloHello")
}

#[test]
fn capture_multiple_commands2() -> Result {
    let code = "
        let CONST_A = 'Hello'

        def 'call-me' [] {
            echo $CONST_A
        }

        def 'say-hi' [] {
            echo (call-me)
        }

        [(say-hi) (call-me)] | str join

    ";

    test().run(code).expect_value_eq("HelloHello")
}

#[test]
fn capture_multiple_commands3() -> Result {
    let code = "
        let CONST_A = 'Hello'

        def 'say-hi' [] {
            echo (call-me)
        }

        def 'call-me' [] {
            echo $CONST_A
        }

        [(call-me) (say-hi)] | str join

    ";

    test().run(code).expect_value_eq("HelloHello")
}

#[test]
fn capture_multiple_commands4() -> Result {
    let code = "
        let CONST_A = 'Hello'

        def 'call-me' [] {
            echo $CONST_A
        }

        def 'say-hi' [] {
            echo (call-me)
        }

        [(call-me) (say-hi)] | str join

    ";

    test().run(code).expect_value_eq("HelloHello")
}

#[test]
fn capture_row_condition() -> Result {
    test()
        .run(r#"let name = "foo"; [foo] | where $'($name)' =~ $it | str join"#)
        .expect_value_eq("foo")
}

#[test]
fn starts_with_operator_succeeds() -> Result {
    test()
        .run("[Moe Larry Curly] | where $it starts-with L | str join")
        .expect_value_eq("Larry")
}

#[test]
fn not_starts_with_operator_succeeds() -> Result {
    test()
        .run("[Moe Larry Curly] | where $it not-starts-with L | str join")
        .expect_value_eq("MoeCurly")
}

#[test]
fn ends_with_operator_succeeds() -> Result {
    test()
        .run("[Moe Larry Curly] | where $it ends-with ly | str join")
        .expect_value_eq("Curly")
}

#[test]
fn not_ends_with_operator_succeeds() -> Result {
    test()
        .run("[Moe Larry Curly] | where $it not-ends-with y | str join")
        .expect_value_eq("Moe")
}

#[rstest]
#[case::old_date_older_than_duration("2020-01-01 older-than 1wk", true)]
#[case::old_date_newer_than_duration("2020-01-01 newer-than 1wk", false)]
#[case::now_newer_than_duration("(date now) newer-than 1wk", true)]
#[case::now_older_than_duration("(date now) older-than 1wk", false)]
#[case::older_than_date("2020-01-01 older-than 2021-01-01", true)]
#[case::newer_than_date("2020-01-01 newer-than 2021-01-01", false)]
#[case::older_than_is_strict("2020-01-01 older-than 2020-01-01", false)]
#[case::newer_than_is_strict("2020-01-01 newer-than 2020-01-01", false)]
#[case::offsets_compare_as_instants(
    "2020-01-01T00:00:00+02:00 older-than 2020-01-01T00:00:00+00:00",
    true
)]
#[case::const_compares_two_dates("const x = (2020-01-01 older-than 2021-01-01); $x", true)]
fn point_in_time_operators(#[case] code: &str, #[case] expected: bool) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn older_than_filters_rows_with_untyped_dates() -> Result {
    // `from nuon` hides the column type from the parser, like `ls | where modified ...` does.
    let code = "
        [[name, modified]; [old, 2020-01-01], [new, ((date now) - 1day)]]
        | to nuon
        | from nuon
        | where modified older-than 2wk
        | get name
    ";

    test().run(code).expect_value_eq(["old"])
}

#[test]
fn older_than_skips_rows_without_a_date() -> Result {
    let code = "
        '[[name, modified]; [none, null], [old, 2020-01-01]]'
        | from nuon
        | where modified older-than 2wk
        | get name
    ";

    test().run(code).expect_value_eq(["old"])
}

#[test]
fn older_than_null_on_untyped_column_parses() -> Result {
    // An `any` column against `nothing` types as `bool`, as `where a < null` does, so the row
    // condition is accepted.
    let code = "'[[a]; [2020-01-01]]' | from nuon | where a older-than null | length";

    test().run(code).expect_value_eq(0)
}

#[rstest]
#[case::const_binding("const x = (2020-01-01 older-than 1wk); $x")]
#[case::match_pattern("match true { (2020-01-01 newer-than 1wk) => 1, _ => 2 }")]
fn point_in_time_duration_is_not_a_constant(#[case] code: &str) -> Result {
    // A duration is counted back from now, and the clock can't be read while parsing.
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::ParseTimeEval { report: msg, .. } if msg.contains("not_a_constant")
    );
    Ok(())
}

#[test]
fn point_in_time_duration_is_not_a_constant_default() -> Result {
    let err = test()
        .run("def f [--x = (2020-01-01 older-than 1wk)] { $x }; f")
        .expect_parse_error()?;
    assert_matches!(err, ParseError::NonConstantDefaultValue(_));
    Ok(())
}

#[rstest]
#[case::less_than("(date now) < 2wk", "`$date older-than 2wk`")]
#[case::greater_than("(date now) > 2wk", "`$date newer-than 2wk`")]
#[case::less_than_or_equal("(date now) <= 2wk", "`$date <= (date now) - 2wk`")]
#[case::greater_than_or_equal("(date now) >= 2wk", "`$date >= (date now) - 2wk`")]
#[case::duration_first_ordering("2wk < (date now)", "put the datetime on the left")]
#[case::duration_first_older_than("1wk older-than (date now)", "the datetime goes on the left")]
#[case::duration_first_newer_than("1wk newer-than 1wk", "the datetime goes on the left")]
fn date_duration_parse_error_help(#[case] code: &str, #[case] expected: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::OperatorIncompatibleTypes { help: Some(help), .. } if help.contains(expected)
    );
    Ok(())
}

#[rstest]
#[case::ordering(
    "'[[d]; [2020-01-01]]' | from nuon | where d < 2wk",
    "`$date older-than 2wk`"
)]
#[case::duration_first(
    "'[[d]; [1wk]]' | from nuon | where d older-than 2wk",
    "the datetime goes on the left"
)]
fn date_duration_runtime_error_help(#[case] code: &str, #[case] expected: &str) -> Result {
    let err = test().run(code).expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::OperatorIncompatibleTypes { help: Some(help), .. } if help.contains(expected)
    );
    Ok(())
}

#[test]
fn unrelated_ordering_error_has_no_date_help() -> Result {
    let err = test().run("1 < 'a'").expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::OperatorIncompatibleTypes { help: None, .. }
    );
    Ok(())
}

/// A `oneof` with a member that the operator supports isn't the operand to blame.
#[rstest]
#[case::subtract(
    "def f [x: oneof<float, list<float>>, y: nothing] { $x - $y }",
    Type::Nothing
)]
#[case::concatenate("def f [x: oneof<string, int>, y: int] { $x ++ $y }", Type::Int)]
#[case::boolean("def f [x: oneof<bool, int>, y: int] { $x and $y }", Type::Int)]
#[case::oneof_on_the_right("def f [x: nothing, y: oneof<int, string>] { $x - $y }", Type::Nothing)]
#[case::no_member_is_supported(
    "def f [x: oneof<string, bool>, y: int] { $x - $y }",
    Type::one_of([Type::String, Type::Bool])
)]
fn operator_error_blames_the_unsupported_operand(
    #[case] code: &str,
    #[case] expected: Type,
) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::OperatorUnsupportedType { unsupported, .. } if unsupported == expected
    );
    Ok(())
}

/// Each operand has a member that the operator supports, but no two of them go together.
#[rstest]
#[case::add("def f [x: oneof<int, bool>, y: string] { $x + $y }")]
#[case::concatenate("def f [x: oneof<string, int>, y: list<int>] { $x ++ $y }")]
#[case::in_("def f [x: int, y: oneof<string, int>] { $x in $y }")]
#[case::has("def f [x: oneof<string, int>, y: int] { $x has $y }")]
fn operator_error_for_oneof_with_supported_member(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(err, ParseError::OperatorIncompatibleTypes { .. });
    Ok(())
}

#[rstest]
#[case::typed_date("2020-01-01 older-than 'x'")]
#[case::untyped_column("[] | where modified older-than '2wk'")]
fn older_than_rejects_non_date_operand_at_parse_time(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::OperatorUnsupportedType {
            op: "older-than",
            unsupported: Type::String,
            ..
        }
    );
    Ok(())
}

#[test]
fn newer_than_rejects_non_date_operand_at_runtime() -> Result {
    let code = "
        '[[modified]; [yesterday]]'
        | from nuon
        | where modified newer-than 2wk
    ";

    let err = test().run(code).expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::OperatorUnsupportedType {
            op: Operator::Comparison(Comparison::NewerThan),
            unsupported: Type::String,
            ..
        }
    );
    Ok(())
}

#[test]
fn older_than_delegates_to_custom_values() -> Result {
    // A semver is a custom value, so it answers for itself. Without the hand-off, the generic
    // check would report incompatible types instead of an unsupported one.
    let err = test()
        .run("('1.2.3' | into semver) older-than 1wk")
        .expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::OperatorUnsupportedType {
            op: Operator::Comparison(Comparison::OlderThan),
            unsupported: Type::Custom(_),
            ..
        }
    );
    Ok(())
}

#[test]
fn semver_not_in_and_range_equality_delegate_to_custom_values() -> Result {
    test()
        .run("('1.2.3' | into semver) not-in ('>=2.0.0' | into semver-range)")
        .expect_value_eq(true)?;
    test()
        .run("('1.2.3' | into semver) not-in ('>=1.0.0' | into semver-range)")
        .expect_value_eq(false)?;
    test()
        .run("('^1.2' | into semver-range) == ('^1.2' | into semver-range)")
        .expect_value_eq(true)?;
    test()
        .run("('^1.2' | into semver-range) != ('~1.2' | into semver-range)")
        .expect_value_eq(true)?;
    test()
        .run("('^1.2' | into semver-range) == '^1.2'")
        .expect_value_eq(true)?;
    test()
        .run("('^1.2' | into semver-range) != '~1.2'")
        .expect_value_eq(true)
}

#[test]
fn proper_missing_param() -> Result {
    let err = test()
        .run("def foo [x y z w] { }; foo a b c")
        .expect_parse_error()?;
    assert_matches!(err, ParseError::MissingPositional(name, _, _) if name == "w");
    Ok(())
}

#[test]
fn block_arity_check1() -> Result {
    let err = test().run("ls | each { |x, y| 1}").expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::ExpectedWithStringMsg(expected, _) if expected == "1 closure parameter"
    );
    Ok(())
}

// deprecating former support for escapes like `/uNNNN`, dropping test.
#[test]
fn string_escape_unicode_extended() -> Result {
    test().run(r#""\u{015B}\u{1f10b}""#).expect_value_eq("ś🄋")
}

#[test]
fn string_escape_interpolation() -> Result {
    test()
        .run(r#"$"\u{015B}(char hamburger)abc""#)
        .expect_value_eq("ś≡abc")
}

#[test]
fn string_escape_interpolation2() -> Result {
    test()
        .run(r#"$"2 + 2 is \(2 + 2)""#)
        .expect_value_eq("2 + 2 is (2 + 2)")
}

#[test]
fn proper_rest_types() -> Result {
    test()
        .run(
            r#"def foo [--verbose(-v), # my test flag
                   ...rest: int # my rest comment
                ] { if $verbose { "verbose!" } else { "not verbose!" } }; foo"#,
        )
        .expect_value_eq("not verbose!")
}

#[test]
fn single_value_row_condition() -> Result {
    test()
        .run("[[a, b]; [true, false], [true, true]] | where a | length")
        .expect_value_eq(2)
}

#[test]
fn row_condition_non_boolean() -> Result {
    let err = test().run("[1 2 3] | where 1").expect_parse_error()?;
    assert_matches!(err, ParseError::TypeMismatch(Type::Bool, Type::Int, _));
    Ok(())
}

#[test]
fn performance_nested_lists() -> Result {
    // Parser used to be exponential on deeply nested lists
    // TODO: Add a timeout
    let err = test()
        .run("[[[[[[[[[[[[[[[[[[[[[[[[[[[[")
        .expect_parse_error()?;
    assert_matches!(err, ParseError::Unclosed(delimiter, ..) if delimiter == "]");
    Ok(())
}

#[test]
fn performance_nested_modules() -> Result {
    // Parser used to be exponential on deeply nested modules
    // TODO: Add a timeout
    let code = "
        module foo { module foo { module foo { module foo {
        module foo { module foo { module foo { module foo {
        module foo { module foo { module foo { module foo {
        module foo { module foo { module foo { module foo {
        module foo { module foo { module foo { module foo {
        module foo { module foo { module foo { module foo {
        module foo { module foo { module foo { module foo {
        use bar.nu }}}}}}}}}}}}}}}}}}}}}}}}}}}}
    ";
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(err, ParseError::ModuleNotFound(_, module) if module == "bar.nu");
    Ok(())
}

#[test]
fn unary_not_1() -> Result {
    test().run("not false").expect_value_eq(true)
}

#[test]
fn unary_not_2() -> Result {
    test().run("not (false)").expect_value_eq(true)
}

#[test]
fn unary_not_3() -> Result {
    test().run("(not false)").expect_value_eq(true)
}

#[test]
fn unary_not_4() -> Result {
    test()
        .run(r#"if not false { "hello" } else { "world" }"#)
        .expect_value_eq("hello")
}

#[test]
fn unary_not_5() -> Result {
    test()
        .run(r#"if not not not not false { "hello" } else { "world" }"#)
        .expect_value_eq("world")
}

#[test]
fn unary_not_6() -> Result {
    test()
        .run("[[name, present]; [abc, true], [def, false]] | where not present | get name.0")
        .expect_value_eq("def")
}

/// `not` binds looser than comparisons and tighter than `and`, `xor` and `or` (precedence 55 in
/// `help operators`), so `not a == b` is `not (a == b)`.
#[rstest]
#[case::strings(r#"not "a" == "b""#, true)]
#[case::variable("let x = 1; not $x == 2", true)]
#[case::bools("let a = true; let b = false; not $a == $b", true)]
#[case::membership("not 3 in [1 2]", true)]
#[case::and_binds_looser("not true and false", false)]
#[case::or_binds_looser("not false or false", true)]
#[case::double("not not true == false", false)]
#[case::after_operator("true and not 1 == 2", true)]
fn not_precedence(#[case] code: &str, #[case] expected: bool) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn not_precedence_in_row_condition() -> Result {
    test()
        .run("[[a b]; [1 2] [3 4]] | where not a == 1 | get a")
        .expect_value_eq([3])
}

#[rstest]
#[case::mul_then_add_if("2 * 3 + if true { 1 } else { 2 }", 7)]
#[case::sub_left_assoc_if("10 - 3 - if true { 1 } else { 2 }", 6)]
#[case::mul_then_add_match("2 * 3 + match 1 { 1 => 1, _ => 2 }", 7)]
#[case::add_then_mul_if("2 + 3 * if true { 4 } else { 5 }", 14)]
#[case::pow_right_assoc_if("2 ** 3 ** if true { 2 } else { 1 }", 512)]
#[case::pow_then_mul_if("2 ** 3 * if true { 2 } else { 1 }", 16)]
#[case::let_binding_if("let x = 2 * 3 + if true { 1 } else { 2 }; $x", 7)]
#[case::assign_compound_if("mut x = 1; $x += 2 * 3 + if true { 1 } else { 2 }; $x", 8)]
fn math_precedence_with_if_and_match_rhs(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::and_then_or_if("false and true or if true { true } else { false }", true)]
#[case::cmp_then_and_if("1 + 2 == 3 and if true { true } else { false }", true)]
#[case::cmp_then_and_match("1 + 2 == 3 and match 1 { 1 => true, _ => false }", true)]
#[case::not_if("not if true { false } else { true }", true)]
#[case::not_if_same_branches("not if true { false } else { false }", true)]
#[case::not_match("not match 1 { 1 => false, _ => true }", true)]
#[case::not_match_same_branches("not match 1 { 1 => false, _ => false }", true)]
#[case::and_not_if("true and not if true { false } else { true }", true)]
#[case::or_not_if("false and true or not if true { false } else { true }", true)]
#[case::double_not_if("not not if true { true } else { false }", true)]
fn boolean_precedence_with_if_and_match_rhs(#[case] code: &str, #[case] expected: bool) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn row_condition_precedence_with_if_and_match_rhs() -> Result {
    test()
        .run(
            "[[a b]; [1 2] [3 4]] | where a == 1 and if $it.b == 2 { true } else { false } | get a",
        )
        .expect_value_eq([1])?;
    test()
        .run(
            "[[a b]; [1 2] [3 4]] | where a == 1 and match $it.b { 2 => true, _ => false } | get a",
        )
        .expect_value_eq([1])
}

/// `-$x` and `-(expr)` negate a number, duration or filesize.
#[rstest]
#[case::variable("let x = 5; -$x", -5)]
#[case::subexpression("-(2 + 3)", -5)]
#[case::operand("let x = 5; 1 + -$x", -4)]
#[case::list_item("let x = 5; [-$x] | first", -5)]
#[case::record_value("let x = 5; {a: -$x} | get a", -5)]
#[case::constant("const y = -(2 + 3); $y", -5)]
#[case::duration("let x = 5sec; -$x | into int", -5_000_000_000)]
#[case::filesize("let x = 2kB; -$x | into int", -2000)]
#[case::range_start("let x = 1; -$x..1 | first", -1)]
fn unary_minus(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn unary_minus_float() -> Result {
    test().run("let x = 1.5; -$x").expect_value_eq(-1.5)
}

/// An argument passed through to an external command stays the string it spells, as for
/// `^cmd`, even where the `extern` declares untyped rest arguments.
#[test]
fn extern_argument_is_not_negated() -> Result {
    test()
        .run(r#"extern ext [...args]; let s = "tf"; let f = {|| ext -($s) -$s }; "parsed""#)
        .expect_value_eq("parsed")
}

/// Words that start with `-(` but aren't one subexpression stay bare string interpolations.
#[rstest]
#[case::suffix("-(1)px", "-1px")]
#[case::two_groups("-(1)+(2)", "-1+2")]
fn minus_bare_word_interpolation(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn unary_minus_type_error() -> Result {
    let err = test().run("let x = 'a'; -$x").expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::OperatorUnsupportedType {
            op: "-",
            unsupported: Type::String,
            ..
        }
    );
    Ok(())
}

// https://github.com/nushell/nushell/issues/11723
#[test]
fn leading_hyphen_custom_command_and_alias_are_callable() -> Result {
    test()
        .run(r#"def "-test" [x: int, --double] { if $double { $x * 2 } else { $x } }; -test 21 --double"#)
        .expect_value_eq(42)?;
    test()
        .run(r#"def "-test" [] { "ok" }; alias t = -test; t"#)
        .expect_value_eq("ok")
}

// https://github.com/nushell/nushell/issues/11723
#[test]
fn unknown_leading_hyphen_command_fails_as_external() -> Result {
    let err = test().run("-what?").expect_shell_error()?;
    assert_matches!(err, ShellError::ExternalCommand { .. });
    Ok(())
}

// https://github.com/nushell/nushell/issues/11723
#[rstest]
#[case::int("-42", "int")]
#[case::float("-3.5", "float")]
#[case::leading_dot_float("-.5", "float")]
#[case::hex("-0x10", "int")]
#[case::inf("-inf", "float")]
#[case::nan("-NaN", "float")]
#[case::duration("-5sec", "duration")]
#[case::filesize("-10kb", "filesize")]
#[case::range("-3..1", "range")]
fn negative_literals_remain_values(#[case] code: &str, #[case] expected_type: &str) -> Result {
    test()
        .run(format!("{code} | describe"))
        .expect_value_eq(expected_type)
}

#[test]
fn comment_in_multiple_pipelines() -> Result {
    let code = "
        [[name, present]; [abc, true], [def, false]]
        # | where not present
        | get name.0
    ";

    test().run(code).expect_value_eq("abc")
}

#[test]
fn date_literal() -> Result {
    test()
        .run("2022-09-10 | into record | get day")
        .expect_value_eq(10)
}

/// A word written like a date that isn't a valid date is an error, not a bare string or a
/// command name.
#[rstest]
#[case::in_list("[2023-02-29]")]
#[case::command_position("2023-02-29")]
#[case::with_time("[2023-02-29T10:00:00]")]
fn invalid_date_literal(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(err, ParseError::InvalidLiteral(msg, ..) if msg == "not a valid date");
    Ok(())
}

/// Anything after the date other than a time keeps a word a bare string, and so does a real day
/// with a time that isn't one a literal can have.
#[rstest]
#[case::extension("2023-02-29.log")]
#[case::dashed_time("2024-01-15T10-30-00.log")]
#[case::word_after_t("2024-01-15test.txt")]
#[case::hour_only("2024-01-15T10")]
#[case::compact_minutes("2024-01-15T1030")]
#[case::compact_seconds("2024-01-15T103000")]
#[case::bad_hour("2024-01-15T25:00")]
#[case::text_after_zone("2024-01-15[UTC].log")]
#[case::text_after_time_and_zone("2024-01-15T10:30[UTC].txt")]
#[case::not_a_zone("2024-01-15[1]")]
#[case::glob_characters("2025-03-29[ab]")]
#[case::glob_range("2025-03-29[a-z]")]
#[case::glob_on_a_day_that_does_not_exist("2023-02-29[ab]")]
#[case::glob_after_a_time("2025-03-29T12:33[ab]")]
fn date_like_file_name(#[case] word: &str) -> Result {
    test()
        .run(format!("[{word}] | first"))
        .expect_value_eq(word)
}

/// Brackets that don't hold a time zone leave the word a string as a command argument and as a
/// record value, too.
#[rstest]
#[case::argument("echo 2025-03-29[ab]", "2025-03-29[ab]")]
#[case::record_value("{a: 2025-03-29[a-z]} | get a", "2025-03-29[a-z]")]
#[case::custom_command_argument("def f [x] { $x }; f 2025-03-29[abc]", "2025-03-29[abc]")]
fn date_like_glob(#[case] code: &str, #[case] expected: &str) -> Result {
    test().run(code).expect_value_eq(expected)
}

/// A time zone in brackets after a date makes a date in that zone.
#[rstest]
#[case::date_only(
    "2025-03-29[America/New_York]",
    "2025-03-29T00:00:00-04:00 America/New_York"
)]
#[case::wall_clock(
    "2025-03-29T12:33[America/New_York]",
    "2025-03-29T12:33:00-04:00 America/New_York"
)]
#[case::with_offset(
    "2025-03-29T12:33:00.5-04:00[America/New_York]",
    "2025-03-29T12:33:00.500-04:00 America/New_York"
)]
// 02:30 doesn't exist in New York that day; the time moves forward by the gap.
#[case::skipped_time(
    "2025-03-09T02:30[America/New_York]",
    "2025-03-09T03:30:00-04:00 America/New_York"
)]
// 01:30 comes twice that day; the offset picks one.
#[case::repeated_time(
    "2025-11-02T01:30-05:00[America/New_York]",
    "2025-11-02T01:30:00-05:00 America/New_York"
)]
#[case::utc_instant(
    "2025-03-29T16:33Z[Europe/Paris]",
    "2025-03-29T17:33:00+01:00 Europe/Paris"
)]
#[case::any_case(
    "2025-03-29T12:33[europe/paris]",
    "2025-03-29T12:33:00+01:00 Europe/Paris"
)]
// An offset in brackets is a fixed zone, which the date doesn't keep.
#[case::offset_in_brackets("2025-03-29T12:33[+05:30]", "2025-03-29T12:33:00+05:30 +05:30")]
fn zoned_date_literal(#[case] literal: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!("{literal} | format date '%+ %:Q'"))
        .expect_value_eq(expected)?;
    test()
        .run(format!("[{literal}] | first | format date '%+ %:Q'"))
        .expect_value_eq(expected)?;
    test()
        .run(format!("{{at: {literal}}} | get at | format date '%+ %:Q'"))
        .expect_value_eq(expected)
}

/// A date with a time zone the database doesn't have, or with an offset that isn't the zone's,
/// is an error, not a bare string.
#[rstest]
#[case::unknown_zone(
    "[2025-03-29[Mars/Olympus_Mons]]",
    "unknown time zone `Mars/Olympus_Mons`"
)]
#[case::unknown_zone_command_position(
    "2025-03-29T12:33[Mars/Olympus_Mons]",
    "unknown time zone `Mars/Olympus_Mons`"
)]
#[case::conflicting_offset(
    "[2025-03-29T12:33-05:00[America/New_York]]",
    "offset doesn't match the time zone"
)]
#[case::invalid_day("[2023-02-29[UTC]]", "not a valid date")]
fn invalid_zoned_date_literal(#[case] code: &str, #[case] expected: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(err, ParseError::InvalidLiteral(msg, ..) if msg == expected);
    Ok(())
}

/// A date and time without seconds is a date, as jiff reads RFC 3339 and ISO 8601.
#[test]
fn date_literal_without_seconds() -> Result {
    test()
        .run("[2024-01-15T10:00] | first | to nuon")
        .expect_value_eq("2024-01-15T10:00:00+00:00")
}

/// A zone in brackets is part of a date literal, and the date keeps it.
#[test]
fn date_literal_with_zone_name_is_a_date() -> Result {
    test()
        .run("[2024-01-15T10:30:00Z[UTC]] | first | format date '%+ %:Q'")
        .expect_value_eq("2024-01-15T10:30:00+00:00 UTC")
}

#[test]
fn and_and_or() -> Result {
    test().run("true and false or true").expect_value_eq(true)
}

#[test]
fn and_and_xor() -> Result {
    // Assumes the precedence NOT > AND > XOR > OR
    test()
        .run("true and true xor true and false")
        .expect_value_eq(true)
}

#[test]
fn or_and_xor() -> Result {
    // Assumes the precedence NOT > AND > XOR > OR
    test()
        .run("true or false xor true or false")
        .expect_value_eq(true)
}

#[test]
fn unbalanced_delimiter() -> Result {
    let err = test().run("{a:{b:5}}}").expect_parse_error()?;
    assert_matches!(err, ParseError::Unbalanced("{", "}", ..));
    Ok(())
}

#[test]
fn unbalanced_delimiter2() -> Result {
    let err = test().run("{}#.}").expect_parse_error()?;
    assert_matches!(err, ParseError::Unbalanced("{", "}", ..));
    Ok(())
}

#[test]
fn unbalanced_delimiter3() -> Result {
    let err = test().run("{").expect_parse_error()?;
    assert_matches!(err, ParseError::Unclosed(delimiter, ..) if delimiter == "}");
    Ok(())
}

#[test]
fn unbalanced_delimiter4() -> Result {
    let err = test().run("}").expect_parse_error()?;
    assert_matches!(err, ParseError::Unbalanced("{", "}", ..));
    Ok(())
}

#[test]
fn unbalanced_parens1() -> Result {
    let err = test().run(")").expect_parse_error()?;
    assert_matches!(err, ParseError::Unbalanced("(", ")", ..));
    Ok(())
}

#[test]
fn unbalanced_parens2() -> Result {
    let err = test().run(r#"("("))"#).expect_parse_error()?;
    assert_matches!(err, ParseError::Unbalanced("(", ")", ..));
    Ok(())
}

#[cfg(feature = "plugin")]
mod plugin_tests {
    use super::*;

    #[test]
    fn plugin_use_with_string_literal() -> Result {
        let err = test()
            .run("plugin use 'nu-plugin-math'")
            .expect_parse_error()?;
        assert_matches!(
            err,
            ParseError::LabeledErrorWithHelp { error, .. } if error == "Plugin registry file not set"
        );
        Ok(())
    }

    #[test]
    fn plugin_use_with_string_constant() -> Result {
        let input = "
            const file = 'nu-plugin-math'
            plugin use $file
        ";
        // should not fail with `not a constant`
        let err = test().run(input).expect_parse_error()?;
        assert_matches!(
            err,
            ParseError::LabeledErrorWithHelp { error, .. } if error == "Plugin registry file not set"
        );
        Ok(())
    }

    #[test]
    fn plugin_use_with_string_variable() -> Result {
        let input = "
            let file = 'nu-plugin-math'
            plugin use $file
        ";
        let err = test().run(input).expect_parse_error()?;
        assert_matches!(err, ParseError::ParseTimeEval { .. });
        Ok(())
    }

    #[test]
    fn plugin_use_with_non_string_constant() -> Result {
        let input = "
            const file = 6
            plugin use $file
        ";
        let err = test().run(input).expect_parse_error()?;
        assert_matches!(err, ParseError::TypeMismatch(Type::String, Type::Int, _));
        Ok(())
    }
}

#[test]
fn extern_errors_with_no_space_between_params_and_name_1() -> Result {
    let err = test().run("extern cmd[]").expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::LabeledErrorWithHelp { label, .. } if label == "expected space"
    );
    Ok(())
}

#[test]
fn extern_errors_with_no_space_between_params_and_name_2() -> Result {
    let err = test().run("extern cmd(--flag)").expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::LabeledErrorWithHelp { label, .. } if label == "expected space"
    );
    Ok(())
}

#[test]
fn duration_with_float_number() -> Result {
    test()
        .run(".6min")
        .expect_value_eq(std::time::Duration::from_secs(36))
}

#[test]
fn extern_with_reserved_variable_name_1() -> Result {
    test().run("extern cmd [in, --env]").expect_value_eq(())
}

#[test]
fn extern_with_reserved_variable_name_2() -> Result {
    test()
        .run("export extern cmd (in, --env, ...nu)")
        .expect_value_eq(())
}

#[test]
fn extern_allows_default_value_in_signature() -> Result {
    test().run("extern cmd [in: bool=true]").expect_value_eq(())
}

#[test]
fn duration_with_underscores_1() -> Result {
    test()
        .run("420_min")
        .expect_value_eq(std::time::Duration::from_secs(7 * 60 * 60))
}

#[test]
fn duration_with_underscores_2() -> Result {
    test()
        .run("1_000_000sec")
        .expect_value_eq(std::time::Duration::from_secs(1_000_000))
}

#[test]
fn duration_with_underscores_3() -> Result {
    let err = test().run("1_000_d_ay").expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::ExternalCommand { label, .. } if label == "Command `1_000_d_ay` not found"
    );
    Ok(())
}

#[test]
fn duration_with_faulty_number() -> Result {
    let err = test().run("sleep 4-ms").expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::LabeledError(error, _, _) if error == "duration value must be a number"
    );
    Ok(())
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "en_US.utf8")]
#[env(LANG = "en_US.UTF-8")]
#[env(LANGUAGE = "en")]
fn filesize_with_underscores_1() -> Result {
    test()
        .run("420_MB")
        .expect_value_eq(Value::test_filesize(420_000_000))
}

#[test]
#[env(NU_TEST_LOCALE_OVERRIDE = "en_US.utf8")]
#[env(LANG = "en_US.UTF-8")]
#[env(LANGUAGE = "en")]
fn filesize_with_underscores_2() -> Result {
    test()
        .run("1_000_000B")
        .expect_value_eq(Value::test_filesize(1_000_000))
}

#[test]
fn filesize_with_underscores_3() -> Result {
    let err = test().run("42m_b").expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::ExternalCommand { label, .. } if label == "Command `42m_b` not found"
    );
    Ok(())
}

#[test]
fn filesize_is_not_hex() -> Result {
    test().run("0x42b").expect_value_eq(1067)
}

/// A duration or filesize that reaches 2^63 in its base unit is out of range, not saturated to
/// the largest value, whatever unit it is written in.
#[rstest]
#[case::nanoseconds("9223372036854775808ns")]
#[case::bytes("9223372036854775808b")]
#[case::exbibytes("8EiB")]
#[case::days("106752day")]
#[case::below_smallest("-9223372036854775809ns")]
fn unit_literal_out_of_range(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(err, ParseError::LiteralTooLarge(..));
    Ok(())
}

/// Overflow is also caught after scaling by a multi-byte or multi-second unit, at the start of a
/// pipeline and on the right of `let`.
#[rstest]
#[case::kilobytes("9223372036854776KB")]
#[case::kibibytes("9007199254740993KiB")]
#[case::minutes("153722868min")]
#[case::negative_minutes("-153722868min")]
#[case::let_exabytes("let x = 10EB")]
#[case::let_minutes("let x = 153722868min")]
fn unit_literal_scaled_out_of_range(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(err, ParseError::LiteralTooLarge(..));
    Ok(())
}

/// The largest and smallest values fit exactly, also when NUON writes them and reads them back.
#[rstest]
#[case::largest_duration("9223372036854775807ns | into int", i64::MAX)]
#[case::largest_filesize("9223372036854775807b | into int", i64::MAX)]
#[case::smallest_duration("-9223372036854775808ns | into int", i64::MIN)]
#[case::nuon_round_trip(
    "9223372036854775807 | into duration | to nuon | from nuon | into int",
    i64::MAX
)]
fn unit_literal_limits(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

/// A `+` sign works on unit literals as it does on plain numbers.
#[rstest]
#[case::duration("+5sec == 5sec")]
#[case::filesize("+1kB == 1kB")]
fn unit_literal_plus_sign(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq(true)
}

#[test]
fn let_variable_type_mismatch() -> Result {
    let err = test().run(r#"let x: int = "foo""#).expect_parse_error()?;
    assert_matches!(err, ParseError::TypeMismatch(Type::Int, Type::String, _));
    Ok(())
}

#[test]
#[exp(ENFORCE_RUNTIME_ANNOTATIONS)]
fn let_variable_table_runtime_cast() -> Result {
    let code = "
        let x: table = echo [[a]; [1]]
        $x | describe
    ";
    test().run(code).expect_value_eq("table<a: int>")
}

#[test]
#[exp(ENFORCE_RUNTIME_ANNOTATIONS)]
fn let_variable_table_runtime_mismatch() -> Result {
    let code = "
        mut x: table<b: int> = echo [[b]; [1]]
        $x = [[a]; [1]]
    ";
    let err = test().run(code).expect_parse_error()?;

    // This conversion should fail due to a key mismatch
    assert_matches!(
        err,
        ParseError::OperatorIncompatibleTypes { op, lhs, rhs, .. }
            if op == "=" && lhs.to_string() == "table<b: int>" && rhs.to_string() == "table<a: int>"
    );
    Ok(())
}

#[test]
#[exp(ENFORCE_RUNTIME_ANNOTATIONS)]
fn mut_variable_table_runtime_mismatch() -> Result {
    let code = "
        mut x: table<b: int> = echo [[b]; [1]]
        $x = [[a]; [1]]
    ";
    let err = test().run(code).expect_parse_error()?;

    assert_matches!(
        err,
        ParseError::OperatorIncompatibleTypes {
            op: "=",
            lhs: Type::Table(lhs),
            rhs: Type::Table(rhs),
            ..
        } if lhs == [("b".into(), Type::Int)].into_iter().collect()
            && rhs == [("a".into(), Type::Int)].into_iter().collect()
    );

    Ok(())
}

#[test]
#[exp(ENFORCE_RUNTIME_ANNOTATIONS)]
fn let_variable_record_runtime_cast() -> Result {
    let code = "
        let x: record<a: int> = echo {a: 1}
        $x | describe
    ";
    test().run(code).expect_value_eq("record<a: int>")
}

#[test]
#[exp(ENFORCE_RUNTIME_ANNOTATIONS)]
fn let_variable_record_runtime_mismatch() -> Result {
    let code = "
        let x: record<b: int> = echo {a: 1}
        $x | describe
    ";
    let err = test().run(code).expect_shell_error()?;

    // This conversion should fail due to a key mismatch
    let err = err.into_labeled()?;
    assert_eq!(err.code.as_deref(), Some("nu::shell::type_mismatch"));
    let labels = err
        .labels
        .iter()
        .map(|label| label.text.as_str())
        .collect::<Vec<_>>();
    assert_contains("expected record<b: int>, got record<a: int>", labels);
    Ok(())
}

#[rstest]
#[case::string("a", "list<record<b: int>>")]
#[case::string_int("a.0", "record<b: int>")]
#[case::string_int_string("a.0.b", "int")]
#[case::string_string_int("a.b.0", "int")]
#[nu_test_support::test]
#[exp(CELL_PATH_TYPES)]
fn let_assign_record_cell_path_to_wrong_type(
    #[case] cell_path: &str,
    #[case] inferred_type: &str,
) -> Result {
    let mut tester = test();
    let () = tester.run("let foo = {a: [{b: 1}]}")?;
    let err = tester
        .run(format!("let bar: string = $foo.{cell_path}"))
        .expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::TypeMismatch(Type::String, found, _) if found.to_string() == inferred_type
    );
    Ok(())
}

#[rstest]
#[case::int("0", "record<a: record<b: list<int>>>")]
#[case::int("0.a", "record<b: list<int>>")]
#[case::int("0.a.b", "list<int>")]
#[case::int("0.a.b.0", "int")]
#[case::string("a", "list<record<b: list<int>>>")]
#[case::string_int("a.0", "record<b: list<int>>")]
#[case::string_int_string("a.0.b", "list<int>")]
#[case::string_string("a.b", "list<list<int>>")]
#[case::string_string_int("a.b.0", "list<int>")]
#[case::string_string_int_int("a.b.0.0", "int")]
#[nu_test_support::test]
#[exp(CELL_PATH_TYPES)]
fn let_assign_list_cell_path_to_wrong_type(
    #[case] cell_path: &str,
    #[case] inferred_type: &str,
) -> Result {
    let mut tester = test();
    let () = tester.run("let foo = [{a: {b: [1]}}]")?;
    let err = tester
        .run(format!("let bar: string = $foo.{cell_path}"))
        .expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::TypeMismatch(Type::String, found, _) if found.to_string() == inferred_type
    );
    Ok(())
}

#[rstest]
#[case::int("0", "record<a: record<b: list<int>>>")]
#[case::int_string("0.a", "record<b: list<int>>")]
#[case::int_string_string("0.a.b", "list<int>")]
#[case::int_string_string_int("0.a.b.0", "int")]
#[case::string("a", "list<record<b: list<int>>>")]
#[case::string_int("a.0", "record<b: list<int>>")]
#[case::string_int_string("a.0.b", "list<int>")]
#[case::string_string("a.b", "list<list<int>>")]
#[case::string_string_int("a.b.0", "list<int>")]
#[case::string_string_int_int("a.b.0.0", "int")]
#[nu_test_support::test]
#[exp(CELL_PATH_TYPES)]
fn let_assign_table_cell_path_to_wrong_type(
    #[case] cell_path: &str,
    #[case] inferred_type: &str,
) -> Result {
    let mut tester = test();
    let () = tester.run("let foo = [[a]; [{b: [1]}]]")?;
    let err = tester
        .run(format!("let bar: string = $foo.{cell_path}"))
        .expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::TypeMismatch(Type::String, found, _) if found.to_string() == inferred_type
    );
    Ok(())
}

#[rstest]
#[case::int("5?", "oneof<record<a: record<b: list<int>>>, nothing>")]
#[case::int_string("0?.a", "oneof<record<b: list<int>>, nothing>")]
#[case::last_member("0.a.b.5?", "oneof<int, nothing>")]
#[nu_test_support::test]
#[exp(CELL_PATH_TYPES)]
fn optional_cell_path_type_includes_nothing(
    #[case] cell_path: &str,
    #[case] inferred_type: &str,
) -> Result {
    let mut tester = test();
    let () = tester.run("let foo = [{a: {b: [1]}}]")?;
    let err = tester
        .run(format!("let bar: string = $foo.{cell_path}"))
        .expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::TypeMismatch(Type::String, found, _) if found.to_string() == inferred_type
    );
    Ok(())
}

#[rstest]
#[case::let_nothing("let l = [1]; let x: nothing = $l.5?; $x", ())]
#[case::nothing_param("def f [x: nothing] { 'ok' }; let l = [1]; f $l.5?", "ok")]
#[case::let_element_type("let l = [1]; let x: int = $l.0?; $x", 1)]
#[nu_test_support::test]
#[exp(CELL_PATH_TYPES)]
fn optional_cell_path_fits_nothing_or_element_type(
    #[case] code: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn let_variable_disallows_completer() -> Result {
    let err = test()
        .run("let x: int@completer = 42")
        .expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::LabeledErrorWithHelp { error, .. } if error == "Unexpected custom completer in type spec"
    );
    Ok(())
}

#[test]
fn def_with_input_output() -> Result {
    test()
        .run("def foo []: nothing -> int { 3 }; foo")
        .expect_value_eq(3)
}

#[test]
fn def_with_input_output_with_line_breaks() -> Result {
    let code = "
        def foo []: [
          nothing -> int
        ] { 3 }; foo
    ";

    test().run(code).expect_value_eq(3)
}

#[test]
fn def_with_multi_input_output_with_line_breaks() -> Result {
    let code = "
        def foo []: [
          nothing -> int
          string -> int
        ] { 3 }; foo
    ";

    test().run(code).expect_value_eq(3)
}

#[test]
fn def_with_multi_input_output_without_commas() -> Result {
    test()
        .run("def foo []: [nothing -> int string -> int] { 3 }; foo")
        .expect_value_eq(3)
}

#[test]
fn def_with_multi_input_output_called_with_first_sig() -> Result {
    test()
        .run("def foo []: [int -> int, string -> int] { 3 }; 10 | foo")
        .expect_value_eq(3)
}

#[test]
fn def_with_multi_input_output_called_with_second_sig() -> Result {
    test()
        .run(r#"def foo []: [int -> int, string -> int] { 3 }; "bob" | foo"#)
        .expect_value_eq(3)
}

#[test]
fn def_with_input_output_mismatch_1() -> Result {
    let err = test()
        .run("def foo []: [int -> int, string -> int] { 3 }; foo")
        .expect_parse_error()?;
    assert_matches!(err, ParseError::InputMismatch(input, _) if input == "nothing");
    Ok(())
}

#[test]
fn def_with_input_output_mismatch_2() -> Result {
    let err = test()
        .run("def foo []: [int -> int, string -> int] { 3 }; {x: 2} | foo")
        .expect_parse_error()?;
    assert_matches!(err, ParseError::InputMismatch(input, _) if input == "record<x: int>");
    Ok(())
}

#[test]
fn def_with_input_output_broken_1() -> Result {
    let err = test().run("def foo []: int { 3 }").expect_parse_error()?;
    assert_matches!(err, ParseError::Expected(expected, _) if expected == "arrow (->)");
    Ok(())
}

#[test]
fn def_with_input_output_broken_2() -> Result {
    let err = test()
        .run("def foo []: int -> { 3 }")
        .expect_parse_error()?;
    assert_matches!(err, ParseError::MissingType(_));
    Ok(())
}

#[test]
fn def_with_input_output_broken_3() -> Result {
    let err = test()
        .run("def foo []: int -> int@completer {}")
        .expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::LabeledErrorWithHelp { error, .. } if error == "Unexpected custom completer in type spec"
    );
    Ok(())
}

#[test]
fn def_with_input_output_broken_4() -> Result {
    let err = test()
        .run("def foo []: int -> list<int@completer> {}")
        .expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::LabeledErrorWithHelp { error, .. } if error == "Unexpected custom completer in type spec"
    );
    Ok(())
}

#[test]
fn def_with_in_var_let_1() -> Result {
    let code = r#"
        def foo []: [int -> int, string -> int] {
            let x = $in
            if ($x | describe) == "int" { 3 } else { 4 }
        }
        "100" | foo
    "#;
    test().run(code).expect_value_eq(4)
}

#[test]
fn def_with_in_var_let_2() -> Result {
    let code = r#"
        def foo []: [int -> int, string -> int] {
            let x = $in
            if ($x | describe) == "int" { 3 } else { 4 }
        }
        100 | foo
    "#;
    test().run(code).expect_value_eq(3)
}

#[test]
fn def_with_in_var_mut_1() -> Result {
    let code = r#"
        def foo []: [int -> int, string -> int] {
            mut x = $in
            if ($x | describe) == "int" { 3 } else { 4 }
        }
        "100" | foo
    "#;
    test().run(code).expect_value_eq(4)
}

#[test]
fn def_with_in_var_mut_2() -> Result {
    let code = r#"
        def foo []: [int -> int, string -> int] {
            mut x = $in
            if ($x | describe) == "int" { 3 } else { 4 }
        }
        100 | foo
    "#;
    test().run(code).expect_value_eq(3)
}

#[test]
fn properly_nest_captures() -> Result {
    test()
        .run("do { let b = 3; def c [] { $b }; c }")
        .expect_value_eq(3)
}

#[test]
fn properly_nest_captures_call_first() -> Result {
    test()
        .run("do { let b = 3; c; def c [] { $b }; c }")
        .expect_value_eq(3)
}

#[test]
fn properly_typecheck_rest_param() -> Result {
    test()
        .run(r#"def foo [...rest: string] { $rest | length }; foo "a" "b" "c""#)
        .expect_value_eq(3)
}

#[test]
fn implied_collect_has_compatible_type() -> Result {
    test()
        .run("let idx = 3 | $in; $idx < 1")
        .expect_value_eq(false)
}

#[test]
fn record_expected_colon() -> Result {
    // Missing `:` after a record key: either incomplete field (EOF after key)
    // or wrong token where `:` was expected.
    let err = test().run("{ a: 2 b }").expect_parse_error()?;
    assert!(
        matches!(
            &err,
            ParseError::LabeledErrorWithHelp { error, label, .. }
                if error.contains(':')
                    || label.contains(':')
                    || error == "Incomplete record field"
        ),
        "unexpected err: {err:?}"
    );

    let err = test().run("{ a: 2 b 3 }").expect_parse_error()?;
    assert!(
        matches!(
            &err,
            ParseError::LabeledErrorWithHelp { error, label, .. }
                if error.contains(':')
                    || label.contains(':')
                    || error == "Incomplete record field"
        ),
        "unexpected err: {err:?}"
    );
    Ok(())
}

#[test]
fn record_missing_value() -> Result {
    let err = test().run("{ a: 2 b: }").expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::Expected(expected, _) if expected == "value for record field"
    );
    Ok(())
}

#[test]
fn record_type_inferred() -> Result {
    let err = test()
        .run("let foo: string = { 1: 1 }")
        .expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::TypeMismatch(Type::String, found, _) if found.to_string() == "record<1: int>"
    );
    Ok(())
}

#[test]
fn record_force_string_key_names() -> Result {
    test().run("{1kb: 1}.1kb").expect_value_eq(1)
}

#[test]
fn def_requires_body_closure() -> Result {
    let err = test().run("def a [] (echo 4)").expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::Expected(expected, _) if expected == "definition body closure { ... }"
    );
    Ok(())
}

#[test]
#[deps(NU)]
fn not_panic_with_recursive_call() -> Result {
    test()
        .run_multiple([
            "def px [] { if true { 3 } else { px } }",
            "let x = 1",
            "$x | px",
        ])
        .expect_value_eq(3)?;

    test()
        .run_multiple([
            "def px [n=0] { let l = $in; if $n == 0 { return false } else { $l | px ($n - 1) } }",
            "let x = 1",
            "$x | px",
        ])
        .expect_value_eq(false)?;

    test()
        .run_multiple([
            "def px [n=0] { let l = $in; if $n == 0 { return false } else { $l | px ($n - 1) } }",
            "let x = 1",
            "def foo [] { $x }",
            "foo | px",
        ])
        .expect_value_eq(false)?;

    test()
        .run_multiple([
            "def px [n=0] { let l = $in; if $n == 0 { return false } else { $l | px ($n - 1) } }",
            "let x = 1",
            "do {|| $x } | px",
        ])
        .expect_value_eq(false)?;

    let result: CompleteResult = test()
        .cwd("tests/parsing/samples")
        .run("nu recursive_func_with_alias.nu | complete")?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stderr, "");

    Ok(())
}

// https://github.com/nushell/nushell/issues/16040
#[test]
#[deps(TESTBIN_COCOCO)]
fn external_argument_with_subexpressions() -> Result {
    test()
        .run("^cococo foo( ('bar') | $in ++ 'baz' )")
        .expect_value_eq("foobarbaz")?;
    test()
        .run("^cococo foo( 'bar' )('baz')")
        .expect_value_eq("foobarbaz")?;
    test()
        .run(r#"^cococo ")('foo')(""#)
        .expect_value_eq(")('foo')(")?;

    let err = test().run("^cococo foo( 'bar'").expect_parse_error()?;
    assert_matches!(err, ParseError::Unclosed(delimiter, ..) if delimiter == ")");
    Ok(())
}

// https://github.com/nushell/nushell/issues/16332
#[test]
fn quote_escape_but_not_env_shorthand() -> Result {
    test().run(r#""\"=foo""#).expect_value_eq("\"=foo")
}

// https://github.com/nushell/nushell/issues/16586
// Shadowing the `def` keyword used to panic in the REPL; it is now rejected cleanly.
#[rstest]
#[case("def def (=a|s)>")]
#[case("def def [] {}")]
fn redefine_def_should_not_panic(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(err, ParseError::NameIsKeyword(..));
    Ok(())
}

#[test]
fn table_literal_column_var() -> Result {
    let code = "
            let column_name = 'column0'
            let tbl = [[ $column_name column1 ]; [ foo bar ] [ baz car ] [ far fit ]]
            $tbl.column0.0
        ";

    test().run(code).expect_value_eq("foo")
}

#[test]
fn table_literal_column_var_parse_err() -> Result {
    let code = "
            let column_name = {a: 123}
            let tbl = [[ $column_name column1 ]; [ foo bar ] [ baz car ] [ far fit ]]
            $tbl.column0.0
        ";
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(
        err,
        ParseError::LabeledErrorWithHelp { error, label, .. }
            if error == "Table column name not string" && label == "must be a string"
    );
    Ok(())
}

#[test]
fn table_literal_column_var_shell_err() -> Result {
    let code = "
            let column_name = echo {a: 123}
            let tbl = [[ $column_name column1 ]; [ foo bar ] [ baz car ] [ far fit ]]
            $tbl.column0.0
        ";
    let err = test().run(code).expect_shell_error()?;
    assert_matches!(
        err,
        ShellError::CantConvert { to_type, from_type, .. }
            if to_type == "string" && from_type == "record<a: int>"
    );
    Ok(())
}

#[rstest]
#[case::piped_let_assignment("null | let nu: nothing")]
#[case::piped_let_assignment("null | let $in")]
#[case::const_assignment("const env: nothing = null")]
#[case::mut_assignment("mut nu = null")]
#[case::for_loop("for nu in [] {}")]
#[case::for_loop_with_type("for $in: int in [] {}")]
#[case::match_pattern_list("match [1] {[$in] => $in}")]
#[case::match_pattern_list_rest("match [1] {[..$env] => $in}")]
#[case::match_pattern_record("{a: {b: 3}} | match $in {{a: { $nu }} => 10 }")]
fn reserved_variable_name_checking(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert_matches!(err, ParseError::NameIsBuiltinVar(_, _));
    Ok(())
}

#[test]
fn allow_it_as_variable_name() -> Result {
    test()
        .run("let it = 3; [1 2 3 4] | where $it > 2 | length")
        .expect_value_eq(2)
}

#[test]
fn keep_variable_it_after_where() -> Result {
    // Test for https://github.com/nushell/nushell/issues/17380
    test()
        .run("let it = 3; [1 2 3 4] | where $it > 2; $it")
        .expect_value_eq(3)
}

#[test]
#[deps(NU)]
fn external_arg_correctness(playground: Playground) -> Result {
    playground.file(
        "script.nu",
        "
            def main [
                --flag: external_arg
                --flag2: external_arg
                --flag3: external_arg
                arg: external_arg
                arg2: external_arg
                arg3: external_arg
                ...rest: external_arg
            ] {
                [
                    [label value type];
                    [flag $flag ($flag | describe)]
                    [flag2 $flag2 ($flag2 | describe)]
                    [flag3 $flag3 ($flag3 | describe)]
                    [arg $arg ($arg | describe)]
                    [arg2 $arg2 ($arg2 | describe)]
                    [arg3 $arg3 ($arg3 | describe)]
                    [rest $rest ($rest | describe)]
                ]
                | to nuon
            }
            ",
    )?;

    let code = "
            (
                nu script.nu
                    --flag=false
                    --flag2=0001
                    --flag3='{fake: null}'
                    false 0001 '{fake: null}' false 0001 '{fake: null}'
            )
            | from nuon
        ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(test_table![
            ["label", "value", "type"];
            ["flag", "false", "glob"],
            ["flag2", "0001", "glob"],
            ["flag3", "{fake: null}", "string"],
            ["arg", "false", "glob"],
            ["arg2", "0001", "glob"],
            ["arg3", "{fake: null}", "string"],
            ["rest", test_value!(["false", "0001", "{fake: null}"]), "list<oneof<glob, string>>"],
        ])
}
