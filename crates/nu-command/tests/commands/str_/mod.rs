mod into_string;
mod join;

#[cfg(unix)]
use nu_experimental::PIPE_FAIL;
use nu_experimental::REORDER_CELL_PATHS;
use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn trims(playground: Playground) -> Result {
    playground.file(
        "sample.toml",
        r#"
            [dependency]
            name = "nu "
        "#,
    )?;

    let code = "open sample.toml | str trim dependency.name | get dependency.name";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("nu")
}

#[rstest]
#[case::multiple_chars(r#""does it work now?!" | str trim --char "?!""#)]
#[case::empty_char(r#""  hi  " | str trim --char """#)]
fn error_trim_needs_single_char(#[case] code: &str) -> Result {
    let err = test().run(code).expect_shell_error()?;
    assert_contains("char", err.to_string());
    Ok(())
}

#[test]
fn capitalizes(playground: Playground) -> Result {
    playground.file(
        "sample.toml",
        r#"
            [dependency]
            name = "nu"
        "#,
    )?;

    let code = "open sample.toml | str capitalize dependency.name | get dependency.name";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("Nu")
}

#[test]
fn downcases(playground: Playground) -> Result {
    playground.file(
        "sample.toml",
        r#"
            [dependency]
            name = "LIGHT"
        "#,
    )?;

    let code = "open sample.toml | str downcase dependency.name | get dependency.name";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("light")
}

#[test]
fn non_ascii_downcase() -> Result {
    let code = "'ὈΔΥΣΣΕΎΣ' | str downcase";
    test().run(code).expect_value_eq("ὀδυσσεύς")
}

#[test]
fn upcases(playground: Playground) -> Result {
    playground.file(
        "sample.toml",
        r#"
            [package]
            name = "nushell"
        "#,
    )?;

    let code = "open sample.toml | str upcase package.name | get package.name";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("NUSHELL")
}

#[test]
fn non_ascii_upcase() -> Result {
    let code = "'ὀδυσσεύς' | str upcase";
    test().run(code).expect_value_eq("ὈΔΥΣΣΕΎΣ")
}

#[test]
// #[ignore = "Playgrounds are not supported in nu-cmd-extra"]
fn camelcases(playground: Playground) -> Result {
    playground.file(
        "sample.toml",
        r#"
            [dependency]
            name = "THIS_IS_A_TEST"
        "#,
    )?;

    let code = "open sample.toml | str camel-case dependency.name | get dependency.name";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("thisIsATest")
}

#[test]
fn converts_to_int() -> Result {
    let code = r#"
        echo '[{number_as_string: "1"}]'
        | from json
        | into int number_as_string
        | rename number
        | where number == 1
        | get number.0

    "#;

    test().run(code).expect_value_eq(1)
}

#[test]
fn converts_to_float() -> Result {
    let code = r#"
        echo "3.1, 0.0415"
        | split row ","
        | into float
        | math sum
    "#;

    #[expect(clippy::approx_constant)]
    test().run(code).expect_value_eq(3.1415)
}

#[test]
fn find_and_replaces(playground: Playground) -> Result {
    playground.file(
        "sample.toml",
        r#"
            [fortune.teller]
            phone = "1-800-KATZ"
        "#,
    )?;

    let code = r#"
        open sample.toml
        | str replace KATZ "5289" fortune.teller.phone
        | get fortune.teller.phone
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("1-800-5289")
}

#[test]
fn find_and_replaces_without_passing_field(playground: Playground) -> Result {
    playground.file(
        "sample.toml",
        r#"
            [fortune.teller]
            phone = "1-800-KATZ"
        "#,
    )?;

    let code = r#"
        open sample.toml
        | get fortune.teller.phone
        | str replace KATZ "5289"
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("1-800-5289")
}

#[test]
fn regex_error_in_pattern(playground: Playground) -> Result {
    let code = r#"
        'source string'
        | str replace -r 'source \Ufoo' "destination"
    "#;

    let err = test()
        .cwd(playground.path())
        .run(code)
        .expect_shell_error()?;
    assert_contains("Invalid value", err.to_string());
    Ok(())
}

#[test]
fn regex_error_in_pattern_without_input() -> Result {
    let code = r#"[] | str replace -r '[' "destination""#;

    let err = test().run(code).expect_shell_error()?;
    assert_contains("Invalid value", err.to_string());
    Ok(())
}

#[test]
fn find_and_replaces_with_closure() -> Result {
    let code = "
         'source string'
         | str replace 'str' { str upcase }
     ";

    test().run(code).expect_value_eq("source STRing")
}

#[test]
fn find_and_replaces_regex_with_closure() -> Result {
    let code = r#"
         'source string'
         | str replace -r 's(..)ing' {|capture|
           $"($capture) from ($in)"
         }
     "#;

    test().run(code).expect_value_eq("source tr from string")
}

#[test]
fn find_and_replaces_closure_error() -> Result {
    let code = "
         'source string'
         | str replace 'str' { 1 / 0 }
     ";

    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(err, ShellError::DivisionByZero { .. }));
    Ok(())
}

#[test]
fn find_and_replaces_regex_closure_error() -> Result {
    let code = "
         'source string'
         | str replace -r 'str' { 1 / 0 }
     ";

    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(err, ShellError::DivisionByZero { .. }));
    Ok(())
}

#[test]
fn find_and_replaces_closure_type_mismatch() -> Result {
    let code = "
         'source string'
         | str replace 'str' { 42 }
     ";

    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(err, ShellError::RuntimeTypeMismatch { .. }));
    Ok(())
}

#[test]
fn find_and_replaces_regex_closure_type_mismatch() -> Result {
    let code = "
         'source string'
         | str replace -r 'str' { 42 }
     ";

    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(err, ShellError::RuntimeTypeMismatch { .. }));
    Ok(())
}

#[test]
fn substrings_the_input(playground: Playground) -> Result {
    playground.file(
        "sample.toml",
        r#"
            [fortune.teller]
            phone = "1-800-ROBALINO"
        "#,
    )?;

    let code = "
        open sample.toml
        | str substring 6..14 fortune.teller.phone
        | get fortune.teller.phone
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("ROBALINO")
}

#[test]
fn substring_empty_if_start_index_is_greater_than_end_index(playground: Playground) -> Result {
    playground.file(
        "sample.toml",
        r#"
            [fortune.teller]
            phone = "1-800-ROBALINO"
        "#,
    )?;

    let code = "
        open sample.toml
        | str substring 6..4 fortune.teller.phone
        | get fortune.teller.phone
    ";

    test().cwd(playground.path()).run(code).expect_value_eq("")
}

#[test]
fn substrings_the_input_and_returns_the_string_if_end_index_exceeds_length(
    playground: Playground,
) -> Result {
    playground.file(
        "sample.toml",
        r#"
            [package]
            name = "nu-arepas"
        "#,
    )?;

    let code = "
        open sample.toml
        | str substring 0..999 package.name
        | get package.name
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("nu-arepas")
}

#[test]
fn substrings_the_input_and_returns_blank_if_start_index_exceeds_length(
    playground: Playground,
) -> Result {
    playground.file(
        "sample.toml",
        r#"
            [package]
            name = "nu-arepas"
        "#,
    )?;

    let code = "
        open sample.toml
        | str substring 50..999 package.name
        | get package.name
    ";

    test().cwd(playground.path()).run(code).expect_value_eq("")
}

#[test]
fn substrings_the_input_and_treats_start_index_as_zero_if_blank_start_index_given(
    playground: Playground,
) -> Result {
    playground.file(
        "sample.toml",
        r#"
            [package]
            name = "nu-arepas"
        "#,
    )?;

    let code = "
        open sample.toml
        | str substring ..1 package.name
        | get package.name
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("nu")
}

#[test]
fn substrings_the_input_and_treats_end_index_as_length_if_blank_end_index_given(
    playground: Playground,
) -> Result {
    playground.file(
        "sample.toml",
        r#"
            [package]
            name = "nu-arepas"
        "#,
    )?;

    let code = "
        open sample.toml
        | str substring 3.. package.name
        | get package.name
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("arepas")
}

#[test]
fn substring_by_negative_index(playground: Playground) -> Result {
    let mut tester = test().cwd(playground.path());
    tester
        .run("'apples' | str substring 0..-1")
        .expect_value_eq("apples")?;
    tester
        .run("'apples' | str substring 0..<-1")
        .expect_value_eq("apple")
}

#[test]
fn substring_of_empty_string() -> Result {
    let code = "'' | str substring ..0";
    test().run(code).expect_value_eq("")
}

#[test]
fn substring_drops_content_type() -> Result {
    let code = "
        open --raw formats/cargo_sample.toml
        | str substring 0..2
        | metadata
        | $in.content_type?
    ";
    test().cwd(FIXTURES.as_path()).run(code).expect_value_eq(())
}

#[test]
fn str_reverse() -> Result {
    let code = r#"
        echo "nushell" | str reverse
        "#;

    let outcome: String = test().run(code)?;
    assert_contains("llehsun", outcome);
    Ok(())
}

#[rstest]
#[case::combining_accent("a\u{301}b", "ba\u{301}")]
#[case::joined_emoji("👨‍👩‍👧x", "x👨‍👩‍👧")]
#[case::flags("🇩🇪🇯🇵", "🇯🇵🇩🇪")]
fn str_reverse_grapheme_clusters(#[case] input: &str, #[case] expected: &str) -> Result {
    test()
        .run_with_data("str reverse --grapheme-clusters", input)
        .expect_value_eq(expected)
}

#[test]
#[deps(TESTBIN_COCOCO)]
fn test_redirection_trim() -> Result {
    let code = "
        let x = (cococo niceone); $x | str trim | str length
    ";

    test().run(code).expect_value_eq(7)
}

#[rstest]
#[case::bare_negative_ends("'abcde' | str substring -3..-1", "cde")]
#[case::negative_end_on_short_input(r#"'"x"' | str substring 1..-2"#, "x")]
#[case::ends_cross_on_shorter_input(r#"'""' | str substring 1..-2"#, "")]
#[case::exclusive_on_short_input(r#"'""' | str substring 1..<-1"#, "")]
#[case::ends_cross("'abcde' | str substring (-1)..0", "")]
#[case::stepped("'abcdef' | str substring 0..2..5", "ace")]
#[case::stepped_to_a_negative_end("'abcdef' | str substring 1..3..-1", "bdf")]
#[case::stepped_graphemes("'aébc' | str substring --grapheme-clusters 1..3..3", "éc")]
#[case::keeps_characters_whole("'aéb' | str substring 1..2", "é")]
#[case::graphemes("'🇯🇵ほげ' | str substring --grapheme-clusters 0..1", "🇯🇵ほ")]
fn substring_takes_the_positions_of_the_range(
    #[case] code: &str,
    #[case] expected: &str,
) -> Result {
    test().run(code).expect_value_eq(expected)
}

// A slice whose start comes after its end is empty.
#[rstest]
#[case::descending("'abcde' | str substring 3..1")]
#[case::descending_negative("'abcde' | str substring (-1)..(-3)")]
#[case::ends_cross("'abcde' | str substring 3..-4")]
fn substring_range_ending_before_its_start_is_empty(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq("")
}

#[test]
fn substring_range_stepping_down_is_an_error() -> Result {
    test()
        .run("'abcdef' | str substring 5..3..0")
        .expect_error_code_eq("nu::shell::range_counts_up")
}

#[rstest]
#[case::regex_from_end(r"'a1 b23 c456' | str index-of --regex --end --range 0..<7 '\d+'", 4)]
#[case::word_boundary(r"'foobar' | str index-of --regex --range 3.. '\bbar'", -1)]
#[case::lookbehind_at_range_end(r"'a123' | str index-of --regex --range ..1 '(?<=a)\d+'", 1)]
#[case::non_overlapping(r"'aaa' | str index-of --regex --end '(?<=\Ka)'", 2)]
#[case::grapheme_restart(r"'🇯🇵x' | str index-of --regex -g '🇵x|\Gx'", -1)]
#[case::regex_graphemes("'🇯🇵🇵🇵' | str index-of --regex -g '🇵🇵'", 1)]
#[case::const_regex(r"const idx = 'abc' | str index-of --regex '\d+'; $idx", -1)]
fn index_of_regex(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::forward("'abcabc' | str index-of --range 1..3 c", 2)]
#[case::from_the_end("'abcabc' | str index-of --range 1..-1 c", 2)]
#[case::ends_cross("'abcabc' | str index-of --range (-1)..0 c", -1)]
#[case::descending("'abcabc' | str index-of --range 3..1 c", -1)]
#[case::descending_negative("'abcabc' | str index-of --range (-1)..(-3) c", -1)]
// A range that selects nothing still has a place, where `''` is found.
#[case::empty_window("'abcabc' | str index-of --range 3..<3 ''", 3)]
#[case::empty_window_past_end("'abcabc' | str index-of --range 9.. ''", 6)]
#[case::empty_window_descending("'abcabc' | str index-of --range 4..2 ''", 4)]
#[case::empty_window_negative("'abcabc' | str index-of --range (-2)..<(-2) ''", 4)]
#[case::empty_string("'' | str index-of --range 0.. ''", 0)]
fn index_of_range(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::inside_emoji("'👩‍💻X' | str index-of -g '💻'", -1)]
#[case::inside_flag("'🇯🇵x' | str index-of -g -e '🇵'", -1)]
#[case::later_match("'👩‍💻X💻' | str index-of -g '💻'", 2)]
#[case::earlier_match("'💻X👩‍💻' | str index-of -g -e '💻'", 0)]
#[case::range_starts_inside_flag("'🇯🇵x🇵' | str index-of -g --range 4.. '🇵'", 2)]
#[case::empty_needle_at_end("'🇯🇵x' | str index-of -g -e ''", 2)]
#[case::empty_input("'' | str index-of -g ''", 0)]
#[case::overlapping_match("'🇯🇵🇵🇵' | str index-of -g '🇵🇵'", 1)]
#[case::reverse_overlap("'🇵🇵🇵' | str index-of -g -e '🇵🇵'", 0)]
#[case::stop_at_range_start("'💻X👩‍💻' | str index-of -g -e --range 4.. '💻'", -1)]
#[case::stop_at_range_end("'👩‍💻X💻' | str index-of -g --range 7..<12 '💻'", -1)]
#[case::empty_window("'🇯🇵x' | str index-of -g --range 8..<8 ''", 1)]
#[case::byte_index("'🇯🇵x' | str index-of -b '🇵'", 4)]
fn index_of_grapheme_boundaries(#[case] code: &str, #[case] expected: i64) -> Result {
    test().run(code).expect_value_eq(expected)
}

#[test]
fn index_of_rejects_stepped_range() -> Result {
    test()
        .run("'abcabc' | str index-of --range 0..2..4 c")
        .expect_error_code_eq("nu::shell::incorrect_value")
}

#[test]
fn str_length_and_stats_stream_byte_streams(playground: Playground) -> Result {
    let content = "Ame\u{0301}lie 🇯🇵\r\n今天天气真好\n";
    playground.file("unicode.txt", content)?;
    playground.file("empty.txt", "")?;
    playground.file("invalid.bin", [0x61u8, 0xFF, 0x62])?;

    let mut tester = test().cwd(playground.path());

    // str length across -b, -c, -g on Unknown (file) and String (str join) byte streams
    tester
        .run("open --raw unicode.txt | str length")
        .expect_value_eq(content.len() as i64)?;
    tester
        .run("open --raw unicode.txt | str length --chars")
        .expect_value_eq(content.chars().count() as i64)?;
    tester
        .run("open --raw unicode.txt | str length --grapheme-clusters")
        .expect_value_eq(16)?;
    tester
        .run("open --raw empty.txt | str length")
        .expect_value_eq(0)?;
    tester
        .run("open --raw empty.txt | str length --grapheme-clusters")
        .expect_value_eq(0)?;
    tester
        .run(r#"['hello' 'world'] | str join "\n" | str length"#)
        .expect_value_eq(11)?;

    // str stats on Unknown (file) byte stream matches in-memory string stats
    tester
        .run("let s = open --raw unicode.txt | into string; (open --raw unicode.txt | str stats) == ($s | str stats)")
        .expect_value_eq(true)?;
    tester
        .run("(open --raw empty.txt | str stats) == ('' | str stats)")
        .expect_value_eq(true)?;

    // PipelineMetadata (file provenance) is preserved for both commands
    tester
        .run("(open --raw unicode.txt | str length | metadata | get source) == (open --raw unicode.txt | metadata | get source)")
        .expect_value_eq(true)?;
    tester
        .run("(open --raw unicode.txt | str stats | metadata | get source) == (open --raw unicode.txt | metadata | get source)")
        .expect_value_eq(true)?;

    // Binary stream rejected at runtime by str length
    tester
        .run("do { open --raw unicode.txt | into binary } | str length")
        .expect_error_code_eq("nu::shell::only_supports_this_input_type")?;

    // Malformed UTF-8 Unknown streams coerce to binary and produce legacy Value::Error
    for code in [
        "open --raw invalid.bin | str length",
        "open --raw invalid.bin | str stats",
    ] {
        let val: Value = tester.run(code)?;
        let err = val.unwrap_error().unwrap_err();
        assert!(matches!(
            err,
            ShellError::OnlySupportsThisInputType {
                ref exp_input_type,
                ref wrong_type,
                ..
            } if exp_input_type == "string" && wrong_type == "binary"
        ));
    }
    Ok(())
}

#[test]
#[deps(TESTBIN_COCOCO, TESTBIN_FAIL)]
fn str_length_and_stats_external_stream_trim_and_exit() -> Result {
    let mut tester = test();
    // External command trailing newline is trimmed (matching ByteStream::into_value)
    tester
        .run("cococo 'hello world' | str length")
        .expect_value_eq(11)?;
    tester
        .run("cococo 'hello world' | str stats | get words")
        .expect_value_eq(2)?;
    tester
        .run("cococo 'hello world' | str stats | get bytes")
        .expect_value_eq(11)?;

    // Non-zero exit code from external command propagates
    tester
        .run("fail 3 | str length")
        .expect_error_code_eq("nu::shell::non_zero_exit_code")?;
    tester
        .run("fail 3 | str stats")
        .expect_error_code_eq("nu::shell::non_zero_exit_code")
}

#[cfg(unix)]
#[test]
fn str_length_and_stats_child_exit_precedes_utf8_errors() -> Result {
    let mut tester = test();

    // Child exiting 7 with malformed or valid payload must report exit code 7, not UTF-8/type error.
    for cmd in [
        "str length",
        "str length --chars",
        "str length --grapheme-clusters",
        "str stats",
    ] {
        tester
            .run(format!(
                r#"try {{ ^/bin/sh -c 'printf "\377"; exit 7' | {cmd} }} catch {{ |e| $e.exit_code }}"#
            ))
            .expect_value_eq(7)?;
        tester
            .run(format!(
                r#"try {{ ^/bin/sh -c 'printf "hello"; exit 7' | {cmd} }} catch {{ |e| $e.exit_code }}"#
            ))
            .expect_value_eq(7)?;
        // Same malformed payload with normal exit 0 produces legacy Value::Error type mismatch.
        let val: Value = tester.run(format!(r#"^/bin/sh -c 'printf "\377"' | {cmd}"#))?;
        let err = val.unwrap_error().unwrap_err();
        assert!(matches!(
            err,
            ShellError::OnlySupportsThisInputType {
                ref exp_input_type,
                ref wrong_type,
                ..
            } if exp_input_type == "string" && wrong_type == "binary"
        ));
    }
    Ok(())
}

#[cfg(unix)]
#[nu_test_support::test]
#[exp(PIPE_FAIL)]
fn str_length_and_stats_child_exit_precedes_errors_pipefail() -> Result {
    let mut tester = test();
    for cmd in [
        "str length",
        "str length --grapheme-clusters",
        "str stats",
        "str starts-with 'he'",
        "str ends-with 'llo'",
        "str contains 'ell'",
    ] {
        tester
            .run(format!(
                r#"try {{ ^/bin/sh -c 'printf "hello\377"; exit 7' | {cmd} }} catch {{ |e| $e.exit_code }}"#
            ))
            .expect_value_eq(7)?;
    }
    Ok(())
}

#[test]
fn const_grapheme_flags_reject_chars_conflict() -> Result {
    let err = test()
        .run("const x = 'hello' | str length -g -c; $x")
        .expect_parse_error()?;
    assert_contains("--chars (-c)", err.to_string());
    Ok(())
}

#[test]
fn str_predicates_stream_byte_streams(playground: Playground) -> Result {
    let content = "Straße 🇯🇵\r\n今天天气真好\n";
    playground.file("unicode.txt", content)?;
    playground.file("empty.txt", "")?;
    playground.file("invalid_after_match.bin", b"hello\xFFworld")?;

    let mut tester = test().cwd(playground.path());

    // open --raw (Unknown ByteStream) across starts-with, ends-with, contains with and without -i
    tester
        .run("open --raw unicode.txt | str starts-with 'Straße'")
        .expect_value_eq(true)?;
    tester
        .run("open --raw unicode.txt | str starts-with -i 'STRASSE'")
        .expect_value_eq(true)?;
    tester
        .run("open --raw unicode.txt | str starts-with '今天'")
        .expect_value_eq(false)?;
    tester
        .run("open --raw unicode.txt | str ends-with \"真好\n\"")
        .expect_value_eq(true)?;
    tester
        .run("open --raw unicode.txt | str ends-with -i \"真好\n\"")
        .expect_value_eq(true)?;
    tester
        .run("open --raw unicode.txt | str ends-with 'Straße'")
        .expect_value_eq(false)?;
    tester
        .run("open --raw unicode.txt | str contains '🇯🇵'")
        .expect_value_eq(true)?;
    tester
        .run("open --raw unicode.txt | str contains -i 'STRASSE 🇯🇵'")
        .expect_value_eq(true)?;
    tester
        .run("open --raw unicode.txt | str contains 'missing'")
        .expect_value_eq(false)?;

    // Empty file and empty pattern
    for cmd in ["str starts-with ''", "str ends-with ''", "str contains ''"] {
        tester
            .run(format!("open --raw empty.txt | {cmd}"))
            .expect_value_eq(true)?;
        tester
            .run(format!("open --raw unicode.txt | {cmd}"))
            .expect_value_eq(true)?;
    }
    for cmd in [
        "str starts-with 'a'",
        "str ends-with 'a'",
        "str contains 'a'",
    ] {
        tester
            .run(format!("open --raw empty.txt | {cmd}"))
            .expect_value_eq(false)?;
    }

    // String ByteStream via `str join "\n"`
    tester
        .run(r#"['Hello' 'Straße' 'World'] | str join "\n" | str starts-with -i 'hello'"#)
        .expect_value_eq(true)?;
    tester
        .run(r#"['Hello' 'Straße' 'World'] | str join "\n" | str ends-with -i 'WORLD'"#)
        .expect_value_eq(true)?;
    tester
        .run(r#"['Hello' 'Straße' 'World'] | str join "\n" | str contains -i 'strasse'"#)
        .expect_value_eq(true)?;

    // Const evaluation (`run_const`) with `str join`
    tester
        .run(r#"const x = (['Hello' 'World'] | str join "\n" | str starts-with -i 'hello'); $x"#)
        .expect_value_eq(true)?;
    tester
        .run(r#"const x = (['Hello' 'World'] | str join "\n" | str ends-with -i 'world'); $x"#)
        .expect_value_eq(true)?;
    tester
        .run(r#"const x = (['Hello' 'World'] | str join "\n" | str contains -i "o\nw"); $x"#)
        .expect_value_eq(true)?;

    // PipelineMetadata (file provenance) is preserved
    for cmd in [
        "str starts-with 'Straße'",
        "str ends-with \"真好\n\"",
        "str contains '🇯🇵'",
    ] {
        tester
            .run(format!(
                "(open --raw unicode.txt | {cmd} | metadata | get source) == (open --raw unicode.txt | metadata | get source)"
            ))
            .expect_value_eq(true)?;
    }

    // Binary stream rejected at runtime
    for cmd in [
        "str starts-with 'Straße'",
        "str ends-with \"真好\n\"",
        "str contains '🇯🇵'",
    ] {
        tester
            .run(format!(
                "do {{ open --raw unicode.txt | into binary }} | {cmd}"
            ))
            .expect_error_code_eq("nu::shell::only_supports_this_input_type")?;
    }

    // Invalid UTF-8 after early prefix/substring match produces legacy Value::Error
    for cmd in [
        "str starts-with 'hello'",
        "str ends-with 'world'",
        "str contains 'hello'",
        "str starts-with ''",
        "str ends-with ''",
        "str contains ''",
    ] {
        let val: Value = tester.run(format!("open --raw invalid_after_match.bin | {cmd}"))?;
        let err = val.unwrap_error().unwrap_err();
        assert!(matches!(
            err,
            ShellError::OnlySupportsThisInputType {
                ref exp_input_type,
                ref wrong_type,
                ..
            } if exp_input_type == "string" && wrong_type == "binary"
        ));
    }

    // Non-empty cell path on ByteStream falls back to `operate` -> IncompatiblePathAccess
    for cmd in [
        "str starts-with 'Straße' a",
        "str ends-with 'a' a",
        "str contains 'a' a",
    ] {
        let val: Value = tester.run(format!("open --raw unicode.txt | {cmd}"))?;
        let err = val.unwrap_error().unwrap_err();
        assert!(matches!(err, ShellError::IncompatiblePathAccess { .. }));
    }
    Ok(())
}

#[test]
fn const_grapheme_flags_name_code_points_in_error() -> Result {
    let err = test()
        .run("const x = 'abc' | split chars -g -c; $x")
        .expect_parse_error()?;
    assert_contains("--code-points (-c)", err.to_string());
    Ok(())
}

#[test]
#[deps(TESTBIN_COCOCO, TESTBIN_FAIL)]
fn str_predicates_external_stream_trim_and_exit() -> Result {
    let mut tester = test();
    // External command trailing newline is trimmed (matching ByteStream::into_value)
    tester
        .run("cococo 'hello world' | str starts-with 'hello'")
        .expect_value_eq(true)?;
    tester
        .run("cococo 'hello world' | str ends-with 'world'")
        .expect_value_eq(true)?;
    tester
        .run(r#"cococo 'hello world' | str ends-with "\n""#)
        .expect_value_eq(false)?;
    tester
        .run(r#"cococo 'hello world' | str contains "\n""#)
        .expect_value_eq(false)?;
    tester
        .run("cococo 'hello world' | str contains 'lo wo'")
        .expect_value_eq(true)?;

    // Non-zero exit code from external command propagates
    for cmd in ["str starts-with ''", "str ends-with ''", "str contains ''"] {
        tester
            .run(format!("fail 3 | {cmd}"))
            .expect_error_code_eq("nu::shell::non_zero_exit_code")?;
    }
    Ok(())
}

#[test]
fn str_case_commands_support_row_cell_paths() -> Result {
    test()
        .run("[{name: 'a'} {name: 'b'}] | str upcase $.1.name")
        .expect_value_eq(test_value!([{name: "a"}, {name: "B"}]))?;

    test()
        .run("[{name: 'A'} {name: 'B'}] | str downcase $.1.name")
        .expect_value_eq(test_value!([{name: "A"}, {name: "b"}]))?;

    test()
        .run("[{name: 'hello'} {name: 'world'}] | str capitalize $.0.name")
        .expect_value_eq(test_value!([{name: "Hello"}, {name: "world"}]))?;

    test()
        .run("[{pat: 'a.b'} {pat: 'c.d'}] | str escape-regex $.1.pat")
        .expect_value_eq(test_value!([{pat: "a.b"}, {pat: "c\\.d"}]))?;

    test()
        .run("[{name: 'a'}] | str upcase $.5?.name")
        .expect_value_eq(test_value!([{name: "a"}]))
}

#[test]
fn str_upcase_mixed_and_duplicate_cell_paths() -> Result {
    let expected = test_value!([
        {a: "AA", b: "BB"},
        {a: "cc", b: "DD"},
    ]);

    test()
        .run("[{a: 'aa', b: 'bb'} {a: 'cc', b: 'dd'}] | str upcase 0.a b")
        .expect_value_eq(expected.clone())?;

    test()
        .run("[{a: 'aa', b: 'bb'} {a: 'cc', b: 'dd'}] | str upcase b 0.a")
        .expect_value_eq(expected)?;

    test()
        .run("['abcd' 'efgh'] | str substring 1.. 0 0")
        .expect_value_eq(test_value!(["cd", "efgh"]))?;

    test()
        .run("[{a: 'abcd'} {a: 'efgh'}] | str substring 1.. 0.a a")
        .expect_value_eq(test_value!([{a: "cd"}, {a: "fgh"}]))
}

#[test]
fn str_upcase_on_ls_list_stream(playground: Playground) -> Result {
    playground.file("alpha.txt", "")?;
    playground.file("beta.txt", "")?;

    // `ls` emits a ListStream; verify row 0 is uppercased while row 1 remains lowercase.
    let code = "let res = (ls | str upcase $.0.name); [($res.0.name == ($res.0.name | str upcase)), ($res.1.name == ($res.1.name | str downcase))]";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(test_value!([true, true]))
}

#[test]
#[exp(REORDER_CELL_PATHS)]
fn str_upcase_reorders_column_then_row_cell_path(playground: Playground) -> Result {
    playground.file("alpha.txt", "")?;
    playground.file("beta.txt", "")?;

    test()
        .run("[{name: 'a'} {name: 'b'}] | str upcase $.name.1")
        .expect_value_eq(test_value!([{name: "a"}, {name: "B"}]))?;

    test()
        .run("[{name: 'a'} {name: 'b'}] | each { $in } | str upcase $.name.1")
        .expect_value_eq(test_value!([{name: "a"}, {name: "B"}]))?;

    let code = "let res = (ls | str upcase $.name.1); [($res.0.name == ($res.0.name | str downcase)), ($res.1.name == ($res.1.name | str upcase))]";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(test_value!([true, true]))
}
