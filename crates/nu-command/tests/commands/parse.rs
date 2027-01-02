use indoc::indoc;
use nu_protocol::{ByteStream, ByteStreamType, PipelineData, ShellError, Signals, Span};
use nu_test_support::prelude::*;
use nu_utils::consts::LINE_SEPARATOR_STR;
use pretty_assertions::assert_matches;
use rstest::rstest;

mod simple {
    use super::*;

    #[test]
    fn extracts_fields_from_the_given_the_pattern() -> Result {
        let input = indoc! {"
            VAR1=Cheese
            VAR2=JTParsed
            VAR3=NushellSecretIngredient
        "};

        let code = r#"
            $in
            | lines
            | each {|it| $it | parse "{Name}={Value}" }
            | flatten
            | get 1.Value
        "#;

        test()
            .run_with_data(code, input)
            .expect_value_eq("JTParsed")
    }

    #[test]
    fn double_open_curly_evaluates_to_a_single_curly() -> Result {
        let code = r#"
            "{abc}123"
            | parse "{{abc}{name}"
            | get name.0
        "#;

        test().run(code).expect_value_eq("123")
    }

    #[test]
    fn char_lbrace_before_capture() -> Result {
        test()
            .run(r#""1234{56" | parse $'{a}(char lbrace){b}' | get a.0"#)
            .expect_value_eq("1234")
    }

    #[test]
    fn double_brace_at_end_matches_literal_brace_with_capture() -> Result {
        test()
            .run(r#""{hello" | parse "{{foo}" | get foo.0"#)
            .expect_value_eq("hello")
    }

    #[test]
    fn double_brace_at_end_does_not_match_without_brace_in_input() -> Result {
        test()
            .run(r#""hello" | parse "{{foo}" | length"#)
            .expect_value_eq(0)
    }

    #[test]
    fn double_brace_with_suffix_before_capture_stays_literal() -> Result {
        test()
            .run(r#""{foo}x123" | parse "{{foo}x{bar}" | get bar.0"#)
            .expect_value_eq("123")
    }

    #[test]
    fn properly_escapes_text() -> Result {
        let code = r#"
            "(abc)123"
            | parse "(abc){name}"
            | get name.0
        "#;

        test().run(code).expect_value_eq("123")
    }

    #[test]
    fn properly_captures_empty_column() -> Result {
        let code = r#"
            ["1:INFO:component:all is well" "2:ERROR::something bad happened"]
            | parse "{timestamp}:{level}:{tag}:{entry}"
            | get entry.1
        "#;

        test().run(code).expect_value_eq("something bad happened")
    }

    #[rstest]
    #[case::unclosed_name("(abc){name")]
    #[case::lone_open("{")]
    #[case::trailing_open("hello {")]
    #[case::closed_then_open("{name}{")]
    fn errors_when_missing_closing_brace(#[case] pattern: &str) -> Result {
        let err = test()
            .run_with_data(r#"let pattern = $in; "(abc)123" | parse $pattern"#, pattern)
            .expect_shell_error()?;
        assert_matches!(
            err,
            ShellError::DelimiterError { msg, .. }
                if msg == "Found opening `{` without an associated closing `}`"
        );

        Ok(())
    }

    #[test]
    fn escaped_open_brace_is_literal() -> Result {
        test()
            .run(r#""{" | parse "{{" | length"#)
            .expect_value_eq(1)
    }

    #[test]
    fn unmatched_close_brace_is_literal() -> Result {
        test()
            .run(r#""hello}" | parse "hello}" | length"#)
            .expect_value_eq(1)
    }

    #[test]
    fn ignore_multiple_placeholder() -> Result {
        let code = r#"
            ["1:INFO:component:all is well" "2:ERROR::something bad happened"]
            | parse "{_}:{level}:{_}:{entry}"
        "#;

        test().run(code).expect_value_eq(test_table![
            ["level", "entry"];
            ["INFO", "all is well"],
            ["ERROR", "something bad happened"],
        ])
    }
}

mod regex {
    use super::*;

    fn nushell_git_log_oneline() -> &'static str {
        "ae87582c Fix missing invocation errors (#1846)\nb89976da let format access variables also (#1842)"
    }

    #[test]
    fn extracts_fields_with_all_named_groups() -> Result {
        let code = r#"
            $in
            | parse --regex "(?P<Hash>\\w+) (?P<Message>.+) \\(#(?P<PR>\\d+)\\)"
            | get 1.PR
        "#;

        test()
            .run_with_data(code, nushell_git_log_oneline())
            .expect_value_eq("1842")
    }

    #[test]
    fn extracts_fields_with_all_unnamed_groups() -> Result {
        let code = r#"
            $in
            | parse --regex "(\\w+) (.+) \\(#(\\d+)\\)"
            | get 1.capture1
        "#;

        test()
            .run_with_data(code, nushell_git_log_oneline())
            .expect_value_eq("b89976da")
    }

    #[test]
    fn extracts_fields_with_named_and_unnamed_groups() -> Result {
        let code = r#"
            $in
            | parse --regex "(?P<Hash>\\w+) (.+) \\(#(?P<PR>\\d+)\\)"
            | get 1.capture2
        "#;

        test()
            .run_with_data(code, nushell_git_log_oneline())
            .expect_value_eq("let format access variables also")
    }

    #[test]
    fn errors_with_invalid_regex() -> Result {
        let code = r#"
            $in
            | parse --regex "(?P<Hash>\\w+ unfinished capture group"
        "#;

        let err = test()
            .run_with_data(code, nushell_git_log_oneline())
            .expect_shell_error()?;
        let ShellError::InvalidValue { actual, .. } = err else {
            panic!("expected InvalidValue, got {err:?}");
        };
        assert_contains("Opening parenthesis without closing parenthesis", actual);

        Ok(())
    }

    #[test]
    fn parse_works_with_streaming() -> Result {
        test()
            .run(r#"seq char a z | each {|c| $c + " a"} | parse '{letter} {a}' | describe"#)
            .expect_value_eq("table<letter: string, a: string> (stream)")
    }

    #[test]
    fn parse_does_not_truncate_list_streams() -> Result {
        let code = r#"
            [a b c]
            | each {|x| $x}
            | parse --regex "[ac]"
            | length
        "#;

        test().run(code).expect_value_eq(2)
    }

    #[test]
    fn parse_handles_external_stream_chunking(playground: Playground) -> Result {
        let data: String = "abcdefghijklmnopqrstuvwxyz".repeat(1000);
        playground.file("data.txt", &data)?;

        test()
            .cwd(playground.path())
            .run(r#"open data.txt | parse --regex "(abcdefghijklmnopqrstuvwxyz)" | length"#)
            .expect_value_eq(1000)
    }

    #[test]
    fn multiline_regex() -> Result {
        let mut tester = test();

        let pattern = r#"(?ms)^(?<n>\d+)\. (?<text>.*?)(?=$\s^\d|\Z)"#;
        let () = tester.run_with_data("let pattern = $in", pattern)?;

        let input = [
            "1. one\n",
            "2. two and\n",
            "   a half\n",
            "3. three\n",
            "4. four and\n",
            "   some more\n",
        ];
        let byte_stream = PipelineData::ByteStream(
            ByteStream::from_iter(
                input,
                Span::test_data(),
                Signals::empty(),
                ByteStreamType::Unknown,
            ),
            None,
        );

        let code = "parse -r $pattern";
        tester
            .run_raw_with_data(code, byte_stream)
            .and_then(|x| x.body.into_value(Span::test_data()).map_err(Error::from))
            .expect_value_eq(test_table![
              ["n", "text"];
              ["1", "one"],
              ["2", "two and\n   a half"],
              ["3", "three"],
              ["4", "four and\n   some more"]
            ])
    }

    #[test]
    fn parse_stream_preserves_file_source_for_save(playground: Playground) -> Result {
        let source = playground.file("data.txt", "k=one\nk=two\n")?;

        let err = test()
            .cwd(playground.path())
            .run(r#"open --raw data.txt | lines | parse "k={v}" | get v | to text | save --force data.txt"#)
            .expect_error()?;
        assert_contains(
            "pipeline input and output are the same file",
            err.to_string(),
        );
        assert_eq!(std::fs::read_to_string(&source)?, "k=one\nk=two\n");

        // `collect` reads the whole file first, so saving back in place succeeds.
        let () = test().cwd(playground.path()).run(
            r#"open --raw data.txt | lines | parse "k={v}" | collect | get v | to text | save --force data.txt"#,
        )?;
        assert_eq!(
            std::fs::read_to_string(&source)?,
            ["one", "two", ""].join(LINE_SEPARATOR_STR)
        );
        Ok(())
    }

    #[test]
    fn parse_stream_saves_safely_through_hard_link(playground: Playground) -> Result {
        let source = playground.file("data.txt", "k=one\nk=two\n")?;
        std::fs::hard_link(&source, playground.path().join("link.txt"))?;

        let () = test().cwd(playground.path()).run(
            r#"open --raw data.txt | lines | parse "k={v}" | get v | to text | save --force link.txt"#,
        )?;
        assert_eq!(
            std::fs::read_to_string(&source)?,
            ["one", "two", ""].join(LINE_SEPARATOR_STR)
        );
        Ok(())
    }

    #[test]
    fn parse_stream_keeps_source_and_clears_stale_metadata(playground: Playground) -> Result {
        let source = playground.file("data.txt", "k=one\nk=two\n")?;

        let meta: Value = test().cwd(playground.path()).run(
            r#"open --raw data.txt | lines | find "k=" | metadata set {|m| $m | merge {custom_tag: "ok", content_type: "text/plain", path_columns: [v]} } | parse "k={v}" | metadata"#,
        )?;
        let record = meta.as_record()?;
        assert_eq!(
            record.get("source").and_then(|v| v.as_str().ok()),
            Some(source.to_string_lossy().as_ref()),
        );
        assert_eq!(
            record.get("custom_tag").and_then(|v| v.as_str().ok()),
            Some("ok"),
        );
        assert!(record.get("content_type").is_none());
        assert!(record.get("path_columns").is_none());
        assert!(record.get("search_highlight").is_none());
        Ok(())
    }

    #[test]
    fn parse_collected_inputs_keep_custom_metadata_and_drop_file_source(
        playground: Playground,
    ) -> Result {
        let source = playground.file("data.txt", "k=one\n")?;

        // ByteStream is read to completion by `parse`, so FilePath is dropped via `for_collect`,
        // allowing safe in-place save while keeping custom metadata.
        let meta: Value = test().cwd(playground.path()).run(
            r#"open --raw data.txt | metadata set {|m| $m | merge {custom_tag: "ok"} } | parse "k={v}\n" | metadata"#,
        )?;
        let record = meta.as_record()?;
        assert_eq!(
            record.get("custom_tag").and_then(|v| v.as_str().ok()),
            Some("ok"),
        );
        assert!(record.get("source").is_none());
        assert!(record.get("content_type").is_none());

        // Value::List (already in memory) also keeps custom metadata and drops any FilePath.
        let list_meta: Value = test().cwd(playground.path()).run(
            r#"["k=one"] | metadata set {|m| $m | merge {source: "data.txt", custom_tag: "ok"} } | parse "k={v}" | metadata"#,
        )?;
        let list_record = list_meta.as_record()?;
        assert_eq!(
            list_record.get("custom_tag").and_then(|v| v.as_str().ok()),
            Some("ok"),
        );
        assert!(list_record.get("source").is_none());

        // Value::String (already in memory) also keeps custom metadata and drops any FilePath.
        let str_meta: Value = test().cwd(playground.path()).run(
            r#""k=one" | metadata set {|m| $m | merge {source: "data.txt", custom_tag: "ok", content_type: "text/plain"} } | parse "k={v}" | metadata"#,
        )?;
        let str_record = str_meta.as_record()?;
        assert_eq!(
            str_record.get("custom_tag").and_then(|v| v.as_str().ok()),
            Some("ok"),
        );
        assert!(str_record.get("source").is_none());
        assert!(str_record.get("content_type").is_none());

        // Verify saving back to the same file after ByteStream `parse` still succeeds.
        let () = test().cwd(playground.path()).run(
            r#"open --raw data.txt | parse "k={v}\n" | get v | to text | save --force data.txt"#,
        )?;
        assert_eq!(
            std::fs::read_to_string(&source)?,
            format!("one{LINE_SEPARATOR_STR}")
        );
        Ok(())
    }

    #[test]
    fn parse_clears_kdl_metadata_so_to_kdl_accepts_parsed_rows() -> Result {
        let out: String =
            test().run(r#""node \"a_b\"" | from kdl | get 0.args.0 | parse "{x}_{y}" | to kdl"#)?;
        assert_contains("x=a y=b", out);

        let meta: Value = test().run(
            r#""node \"a_b\"" | from kdl | metadata set {|m| $m | merge {custom_tag: "ok"} } | get 0.args.0 | parse "{x}_{y}" | metadata"#,
        )?;
        let record = meta.as_record()?;
        assert!(record.get("nu_kdl").is_none());
        assert_eq!(
            record.get("custom_tag").and_then(|v| v.as_str().ok()),
            Some("ok"),
        );
        Ok(())
    }
}
