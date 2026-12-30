use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn find_with_list_search_with_string() -> Result {
    test()
        .run("[moe larry curly] | find moe | get 0")
        .expect_value_eq("moe")
}

#[test]
fn find_with_list_search_with_char() -> Result {
    test()
        .run("[moe larry curly] | find l")
        .expect_value_eq(["larry", "curly"])
}

#[test]
fn find_with_bytestream_search_with_char(playground: Playground) -> Result {
    playground.file("foo.txt", "ABC")?;
    test()
        .cwd(playground.path())
        .run("open foo.txt | find -i abc | get 0")
        .expect_value_eq("ABC")
}

#[test]
fn find_with_list_search_with_number() -> Result {
    test()
        .run("[1 2 3 4 5] | find 3 | get 0")
        .expect_value_eq(3)
}

#[test]
fn find_with_string_search_with_string() -> Result {
    test()
        .run("'Cargo.toml' | find toml")
        .expect_value_eq("Cargo.toml")
}

#[test]
fn find_with_string_search_with_string_not_found() -> Result {
    test()
        .run("[moe larry curly] | find shemp | is-empty")
        .expect_value_eq(true)
}

#[test]
fn find_with_filepath_search_with_string() -> Result {
    test()
        .run(r#"["amigos.txt", "arepas.clu", "los.txt", "tres.txt"] | find arep"#)
        .expect_value_eq(["arepas.clu"])
}

#[test]
fn find_with_filepath_search_with_multiple_patterns() -> Result {
    test()
        .run(r#"["amigos.txt", "arepas.clu", "los.txt", "tres.txt"] | find arep ami"#)
        .expect_value_eq(["amigos.txt", "arepas.clu"])
}

#[test]
fn find_takes_into_account_linebreaks_in_string() -> Result {
    test()
        .run(r#""atest\nanothertest\nnohit\n" | find a | length"#)
        .expect_value_eq(2)
}

#[test]
fn find_with_regex_in_table_keeps_row_if_one_column_matches() -> Result {
    test()
        .run("[[name nickname]; [Maurice moe] [Laurence larry]] | find --regex ce | get name")
        .expect_value_eq(["Maurice", "Laurence"])
}

#[test]
fn inverted_find_with_regex_in_table_keeps_row_if_none_of_the_columns_matches() -> Result {
    let code =
        "[[name nickname]; [Maurice moe] [Laurence larry]] | find --regex moe --invert | get name";
    test().run(code).expect_value_eq(["Laurence"])
}

#[test]
fn find_in_table_only_keep_rows_with_matches_on_selected_columns() -> Result {
    let code = "[[name nickname]; [Maurice moe] [Laurence larry]] | find r --columns [nickname] | get name";
    test().run(code).expect_value_eq(["Laurence"])
}

#[test]
fn inverted_find_in_table_keeps_row_if_none_of_the_selected_columns_matches() -> Result {
    let code = "[[name nickname]; [Maurice moe] [Laurence larry]] | find r --columns [nickname] --invert | get name";
    test().run(code).expect_value_eq(["Maurice"])
}

#[test]
fn find_in_table_keeps_row_with_single_matched_and_keeps_other_columns() -> Result {
    let code = "[[name nickname Age]; [Maurice moe 23] [Laurence larry 67] [William will 18]] | find Maurice";
    test().run(code).expect_value_eq(test_table![
        ["name", "nickname", "Age"];
        ["Maurice", "moe", 23],
    ])
}

#[test]
fn find_in_table_keeps_row_with_multiple_matched_and_keeps_other_columns() -> Result {
    let code = "[[name nickname Age]; [Maurice moe 23] [Laurence larry 67] [William will 18] [William bill 60]] | find moe William";
    test().run(code).expect_value_eq(test_table![
        ["name", "nickname", "Age"];
        ["Maurice", "moe", 23],
        ["William", "will", 18],
        ["William", "bill", 60],
    ])
}

#[test]
fn find_with_string_search_with_special_char_1() -> Result {
    test()
        .run("[[d]; [a?b] [a*b] [a{1}b] ] | find '?'")
        .expect_value_eq(test_table![
            ["d"];
            ["a?b"],
        ])
}

#[test]
fn find_with_string_search_with_special_char_2() -> Result {
    test()
        .run("[[d]; [a?b] [a*b] [a{1}b]] | find '*'")
        .expect_value_eq(test_table![
            ["d"];
            ["a*b"],
        ])
}

#[test]
fn find_with_string_search_with_special_char_3() -> Result {
    test()
        .run("[[d]; [a?b] [a*b] [a{1}b] ] | find '{1}'")
        .expect_value_eq(test_table![
            ["d"];
            ["a{1}b"],
        ])
}

#[test]
fn find_with_string_search_with_special_char_4() -> Result {
    test()
        .run("[{d: a?b} {d: a*b} {d: a{1}b} {d: a[]b}] | find '['")
        .expect_value_eq(test_table![
            ["d"];
            ["a[]b"],
        ])
}

#[test]
fn find_with_string_search_with_special_char_5() -> Result {
    test()
        .run("[{d: a?b} {d: a*b} {d: a{1}b} {d: a[]b}] | find ']'")
        .expect_value_eq(test_table![
            ["d"];
            ["a[]b"],
        ])
}

#[test]
fn find_with_string_search_with_special_char_6() -> Result {
    test()
        .run("[{d: a?b} {d: a*b} {d: a{1}b} {d: a[]b}] | find '[]'")
        .expect_value_eq(test_table![
            ["d"];
            ["a[]b"],
        ])
}

#[test]
fn find_in_nested_list_dont_match_bracket() -> Result {
    test()
        .run(r#"[ [foo bar] [foo baz] ] | find "[""#)
        .expect_value_eq(Vec::<Value>::new())
}

#[test]
fn find_in_nested_list() -> Result {
    test()
        .run(r#"[ [foo bar] [foo baz] ] | find "foo""#)
        .expect_value_eq(test_value!([["foo", "bar"], ["foo", "baz"],]))
}

#[test]
fn errors_without_search_terms() -> Result {
    test()
        .run("[1 2 3] | find")
        .expect_error_code_eq("nu::shell::missing_parameter")
}

/// The highlighting is only for the display, so the results can be compared and passed on.
#[test]
fn results_are_the_original_data() -> Result {
    test()
        .run("let found = [[name]; [hello]] | find ell; $found.name.0 == hello")
        .expect_value_eq(true)
}

#[rstest]
#[case::terms("find -i a.b c", r"(?i)a\.b|c", vec![], false)]
#[case::regex("find --regex 'a.b' -c [x]", "a.b", vec!["x"], false)]
#[case::last("find --rfind a", "a", vec![], true)]
fn search_is_stored_in_metadata(
    #[case] find: &str,
    #[case] regex: &str,
    #[case] columns: Vec<&str>,
    #[case] last_match_only: bool,
) -> Result {
    test()
        .run(format!(
            "[[x]; [a.b]] | {find} | metadata | get search_highlight"
        ))
        .expect_value_eq(test_record! {
            "regex" => regex,
            "columns" => columns,
            "last_match_only" => last_match_only,
        })
}

#[rstest]
#[case::no_highlight("find --no-highlight a")]
#[case::invert("find --invert b")]
#[case::only_matching("find --only-matching a")]
fn nothing_to_highlight(#[case] find: &str) -> Result {
    test()
        .run(format!(
            "[a] | {find} | metadata | get search_highlight? | is-empty"
        ))
        .expect_value_eq(true)
}

#[rstest]
#[case::dotall("find --dotall --regex 'One.*Two'")]
#[case::dotall_with_multiline("find --dotall --multiline --regex 'One.*Two'")]
#[case::inline_flag("find --multiline --regex '(?s)One.*Two'")]
#[nu_test_support::test]
#[deps(TESTBIN_MEOW)]
fn matches_across_lines(#[case] find: &str, #[ignore] playground: Playground) -> Result {
    playground.file("text.txt", "One\nTwo")?;
    for input in ["\"One\\nTwo\"", "open --raw text.txt", "^meow text.txt"] {
        let () = test()
            .cwd(playground.path())
            .run(format!("{input} | {find} | str replace \"\\r\" ''"))
            .expect_value_eq("One\nTwo")?;
    }
    Ok(())
}

#[test]
fn dotall_without_a_match_gives_nothing() -> Result {
    test()
        .run("\"One\\nTwo\" | find --dotall --regex 'Two.*One'")
        .expect_value_eq(())
}

#[rstest]
#[case::unknown_type("open --raw latin1.txt")]
#[case::marked_as_text("open --raw latin1.txt | into string")]
#[nu_test_support::test]
fn dotall_replaces_invalid_utf8(#[case] input: &str, #[ignore] playground: Playground) -> Result {
    std::fs::write(playground.path().join("latin1.txt"), b"One\xe9\nTwo")?;
    test()
        .cwd(playground.path())
        .run(format!("{input} | find --dotall --regex 'One.*Two'"))
        .expect_value_eq("One\u{fffd}\nTwo")
}
