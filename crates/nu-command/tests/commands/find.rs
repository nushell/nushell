use nu_test_support::prelude::*;
use rstest::rstest;

#[rstest]
#[case::default("moe", "moe")]
#[case::plain("--no-highlight moe", "moe")]
fn find_with_list_search_with_string(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!("[moe larry curly] | find {find_args} | get 0");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "l",
    [
        "larry",
        "curly",
    ]
)]
#[case::plain("--no-highlight l", ["larry", "curly"])]
fn find_with_list_search_with_char(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!("[moe larry curly] | find {find_args}");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default("-i abc", "ABC")]
#[case::plain("-i --no-highlight abc", "ABC")]
fn find_with_bytestream_search_with_char(
    #[ignore] playground: Playground,
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    playground.file("foo.txt", "ABC")?;
    let code = format!("open foo.txt | find {find_args} | get 0");
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(expected)
}

#[rstest]
#[case::default("3", 3)]
#[case::plain("--no-highlight 3", 3)]
fn find_with_list_search_with_number(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!("[1 2 3 4 5] | find {find_args} | get 0");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default("toml", "Cargo.toml")]
#[case::plain("--no-highlight toml", "Cargo.toml")]
fn find_with_string_search_with_string(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!("'Cargo.toml' | find {find_args}");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default("shemp", true)]
#[case::plain("--no-highlight shemp", true)]
fn find_with_string_search_with_string_not_found(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!("[moe larry curly] | find {find_args} | is-empty");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "arep",
    ["arepas.clu"]
)]
#[case::plain("--no-highlight arep", ["arepas.clu"])]
fn find_with_filepath_search_with_string(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!(r#"["amigos.txt", "arepas.clu", "los.txt", "tres.txt"] | find {find_args}"#);
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "arep ami",
    [
        "amigos.txt",
        "arepas.clu",
    ]
)]
#[case::plain("--no-highlight arep ami", ["amigos.txt", "arepas.clu"])]
fn find_with_filepath_search_with_multiple_patterns(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!(r#"["amigos.txt", "arepas.clu", "los.txt", "tres.txt"] | find {find_args}"#);
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default("a", 2)]
#[case::plain("--no-highlight a", 2)]
fn find_takes_into_account_linebreaks_in_string(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!(r#""atest\nanothertest\nnohit\n" | find {find_args} | length"#);
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "--regex ce",
    [
        "Maurice",
        "Laurence",
    ]
)]
#[case::plain(
    "--no-highlight --regex ce",
    ["Maurice", "Laurence"]
)]
fn find_with_regex_in_table_keeps_row_if_one_column_matches(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code =
        format!("[[name nickname]; [Maurice moe] [Laurence larry]] | find {find_args} | get name");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "--regex moe --invert",
    ["Laurence"]
)]
#[case::plain(
    "--no-highlight --regex moe --invert",
    ["Laurence"]
)]
fn inverted_find_with_regex_in_table_keeps_row_if_none_of_the_columns_matches(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code =
        format!("[[name nickname]; [Maurice moe] [Laurence larry]] | find {find_args} | get name");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "r --columns [nickname]",
    ["Laurence"]
)]
#[case::plain(
    "r --no-highlight --columns [nickname]",
    ["Laurence"]
)]
fn find_in_table_only_keep_rows_with_matches_on_selected_columns(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code =
        format!("[[name nickname]; [Maurice moe] [Laurence larry]] | find {find_args} | get name");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "r --columns [nickname] --invert",
    ["Maurice"]
)]
#[case::plain(
    "r --no-highlight --columns [nickname] --invert",
    ["Maurice"]
)]
fn inverted_find_in_table_keeps_row_if_none_of_the_selected_columns_matches(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code =
        format!("[[name nickname]; [Maurice moe] [Laurence larry]] | find {find_args} | get name");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "Maurice",
    test_table![
        ["name", "nickname", "Age"];
        ["Maurice", "moe", 23],
    ]
)]
#[case::plain(
    "--no-highlight Maurice",
    test_table![
        ["name", "nickname", "Age"];
        ["Maurice", "moe", 23],
    ]
)]
fn find_in_table_keeps_row_with_single_matched_and_keeps_other_columns(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!(
        "[[name nickname Age]; [Maurice moe 23] [Laurence larry 67] [William will 18]] | find {find_args}"
    );
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "moe William",
    test_table![
        ["name", "nickname", "Age"];
        ["Maurice", "moe", 23],
        ["William", "will", 18],
        ["William", "bill", 60],
    ]
)]
#[case::plain(
    "--no-highlight moe William",
    test_table![
        ["name", "nickname", "Age"];
        ["Maurice", "moe", 23],
        ["William", "will", 18],
        ["William", "bill", 60],
    ]
)]
fn find_in_table_keeps_row_with_multiple_matched_and_keeps_other_columns(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!(
        "[[name nickname Age]; [Maurice moe 23] [Laurence larry 67] [William will 18] [William bill 60]] | find {find_args}"
    );
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "'?'",
    test_table![
        ["d"];
        ["a?b"],
    ]
)]
#[case::plain(
    "--no-highlight '?'",
    test_table![["d"]; ["a?b"]]
)]
fn find_with_string_search_with_special_char_1(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!("[[d]; [a?b] [a*b] [a{{1}}b] ] | find {find_args}");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "'*'",
    test_table![
        ["d"];
        ["a*b"],
    ]
)]
#[case::plain(
    "--no-highlight '*'",
    test_table![["d"]; ["a*b"]]
)]
fn find_with_string_search_with_special_char_2(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!("[[d]; [a?b] [a*b] [a{{1}}b]] | find {find_args}");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "'{1}'",
    test_table![
        ["d"];
        ["a{1}b"],
    ]
)]
#[case::plain(
    "--no-highlight '{1}'",
    test_table![["d"]; ["a{1}b"]]
)]
fn find_with_string_search_with_special_char_3(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!("[[d]; [a?b] [a*b] [a{{1}}b] ] | find {find_args}");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "'['",
    test_table![
        ["d"];
        ["a[]b"],
    ]
)]
#[case::plain(
    "--no-highlight '['",
    test_table![["d"]; ["a[]b"]]
)]
fn find_with_string_search_with_special_char_4(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!("[{{d: a?b}} {{d: a*b}} {{d: a{{1}}b}} {{d: a[]b}}] | find {find_args}");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "']'",
    test_table![
        ["d"];
        ["a[]b"],
    ]
)]
#[case::plain(
    "--no-highlight ']'",
    test_table![["d"]; ["a[]b"]]
)]
fn find_with_string_search_with_special_char_5(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!("[{{d: a?b}} {{d: a*b}} {{d: a{{1}}b}} {{d: a[]b}}] | find {find_args}");
    test().run(code).expect_value_eq(expected)
}

#[rstest]
#[case::default(
    "'[]'",
    test_table![
        ["d"];
        ["a[]b"],
    ]
)]
#[case::plain(
    "--no-highlight '[]'",
    test_table![["d"]; ["a[]b"]]
)]
fn find_with_string_search_with_special_char_6(
    #[case] find_args: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let code = format!("[{{d: a?b}} {{d: a*b}} {{d: a{{1}}b}} {{d: a[]b}}] | find {find_args}");
    test().run(code).expect_value_eq(expected)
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
