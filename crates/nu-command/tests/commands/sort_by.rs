use nu_protocol::ShellError;
use nu_test_support::prelude::*;
use pretty_assertions::assert_matches;

#[test]
fn by_column() -> Result {
    let code = r#"
        open cargo_sample.toml --raw
        | lines
        | skip 1
        | first 4
        | split column "="
        | sort-by column0
        | skip 1
        | first
        | get column0
        | str trim
    "#;

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("description")
}

#[test]
fn by_invalid_column() -> Result {
    let code = r#"
        open cargo_sample.toml --raw
        | lines
        | skip 1
        | first 4
        | split column "="
        | sort-by ColumnThatDoesNotExist
        | skip 1
        | first
        | get column0
        | str trim
    "#;

    let err = test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_shell_error()?;

    assert_matches!(
        err,
        ShellError::CantFindColumn { col_name, .. } if col_name == "ColumnThatDoesNotExist"
    );
    Ok(())
}

#[test]
fn sort_by_empty() -> Result {
    test()
        .run("[] | sort-by foo")
        .expect_value_eq(Vec::<String>::new())
}

#[test]
fn ls_sort_by_name_sensitive() -> Result {
    test()
        .cwd("tests/fixtures/formats")
        .run("open sample-ls-output.json | sort-by name | select name")
        .expect_value_eq(test_table![
            ["name"];
            ["B.txt"],
            ["C"],
            ["a.txt"],
        ])
}

#[test]
fn ls_sort_by_name_insensitive() -> Result {
    test()
        .cwd("tests/fixtures/formats")
        .run("open sample-ls-output.json | sort-by -i name | select name")
        .expect_value_eq(test_table![
            ["name"];
            ["a.txt"],
            ["B.txt"],
            ["C"],
        ])
}

#[test]
fn ls_sort_by_type_name_sensitive() -> Result {
    test()
        .cwd("tests/fixtures/formats")
        .run("open sample-ls-output.json | sort-by type name | select name type")
        .expect_value_eq(test_table![
            ["name", "type"];
            ["C", "Dir"],
            ["B.txt", "File"],
            ["a.txt", "File"],
        ])
}

#[test]
fn ls_sort_by_type_name_insensitive() -> Result {
    test()
        .cwd("tests/fixtures/formats")
        .run("open sample-ls-output.json | sort-by -i type name | select name type")
        .expect_value_eq(test_table![
            ["name", "type"];
            ["C", "Dir"],
            ["a.txt", "File"],
            ["B.txt", "File"],
        ])
}

#[test]
fn no_column_specified_fails() -> Result {
    test()
        .run("[2 0 1] | sort-by")
        .expect_error_code_eq("nu::shell::missing_parameter")
}

#[test]
fn fail_on_non_iterator() -> Result {
    test()
        .run("1 | sort-by")
        .expect_error_code_eq("nu::parser::input_type_mismatch")
}

#[test]
fn closure_key_is_stable_and_ordered() -> Result {
    test()
        .run("[[a b]; [3 x] [1 y] [2 z] [1 w] [3 v]] | sort-by {|r| $r.a} | get b | str join")
        .expect_value_eq("ywzxv")
}

#[test]
fn closure_key_combined_with_column() -> Result {
    test()
        .run("[[a b]; [1 y] [2 z] [1 w]] | sort-by {|r| $r.a} b | get b | str join")
        .expect_value_eq("wyz")
}

#[test]
fn closure_key_runs_once_per_item() -> Result {
    let code = r#"
        let f = (mktemp)
        1..50 | reverse | sort-by {|x| "." | save --append --force $f; $x} | ignore
        let n = (open --raw $f | str length)
        rm $f
        $n
    "#;
    test().run(code).expect_value_eq(50)
}

#[test]
fn closure_key_error_is_reported() -> Result {
    // Only the item `2` fails, so the error must be the closure's own, whatever the compare order.
    let err = test()
        .run(r#"[3 2 1] | sort-by {|x| if $x == 2 { error make {msg: "key failed"} } else { $x }}"#)
        .expect_labeled_error()?;
    assert_eq!(err.msg, "key failed");
    Ok(())
}

#[test]
fn closure_key_does_not_run_for_single_item() -> Result {
    test()
        .run("[1] | sort-by {|x| error make {msg: boom}} | first")
        .expect_value_eq(1)
}

#[test]
fn later_key_closure_only_runs_on_ties() -> Result {
    // The second key would fail on the `a` row (`null.size`), but `a` never ties on `name`.
    test()
        .run("[[name info]; [b {size: 2}] [b {size: 1}] [a null]] | sort-by name {|r| $r.info.size} | get name | str join")
        .expect_value_eq("abb")?;
    // Same for a key that cannot be converted for one row.
    test()
        .run("[[kind v]; [int 10] [int 9] [str abc]] | sort-by kind {|r| $r.v | into int} | get v | to nuon")
        .expect_value_eq("[9, 10, abc]")
}

#[test]
fn closure_key_may_return_different_values_per_call() -> Result {
    // Used to panic: "user-provided comparison function does not correctly implement a total order".
    test()
        .run("1..100 | sort-by {|x| random int 0..1000} | length")
        .expect_value_eq(100)
}

#[test]
fn later_column_may_be_missing_without_ties() -> Result {
    // `b` is only looked up for rows with the same `a`.
    test()
        .run("[{a: 2} {a: 1, b: 2} {a: 1, b: 1}] | sort-by a b | to nuon")
        .expect_value_eq("[{a: 1, b: 1}, {a: 1, b: 2}, {a: 2}]")
}

#[test]
fn single_row_may_lack_the_column() -> Result {
    test()
        .run("[{b: 1}] | sort-by a | to nuon")
        .expect_value_eq("[[b]; [1]]")
}
