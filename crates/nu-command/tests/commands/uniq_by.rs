use std::collections::HashMap;

use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn removes_duplicate_rows() -> Result {
    let sample = r#"[
        [first_name, last_name, rusty_at,     type];
        [Andrés    , Robalino,  "10/11/2013", A   ],
        [Afonso    , Turner,    "10/12/2013", B   ],
        [Yehuda    , Katz,      "10/11/2013", A   ],
        [JT        , Turner,    "11/12/2011", O   ]
    ]"#;

    let code = "from nuon | uniq-by last_name | length";
    test().run_with_data(code, sample).expect_value_eq(3)
}

#[test]
fn uniq_when_keys_out_of_order() -> Result {
    let code = r#"[{"a": "a", "b": [1,2,3]}, {"b": [1,2,3,4], "a": "a"}] | uniq-by a"#;
    let (outcome,): (HashMap<String, Value>,) = test().run(code)?;
    outcome["a"].assert_eq("a");
    outcome["b"].assert_eq([1, 2, 3]);
    Ok(())
}

#[rstest]
#[case::a("A", 2)]
#[case::b("B", 1)]
fn uniq_counting(#[case] item: &str, #[case] count: u32) -> Result {
    #[rustfmt::skip]
    let code = r#"
        let item = $in

        ["A", "B", "A"]
        | wrap item
        | uniq-by item --count
        | flatten
        | where item == $item
        | get count
        | get 0
    "#;

    test().run_with_data(code, item).expect_value_eq(count)
}

#[test]
fn uniq_unique() -> Result {
    let code = "
        echo [1 2 3 4 1 5]
        | wrap item
        | uniq-by item --unique
        | get item
    ";

    test().run(code).expect_value_eq([2, 3, 4, 5])
}

#[test]
fn table() -> Result {
    let code = "
        [
            [fruit day];
            [apple monday]
            [apple friday]
            [Apple friday]
            [apple monday]
            [pear monday]
            [orange tuesday]
        ]
        | uniq-by fruit
    ";

    let expected = "
        [
            [fruit day];
            [apple monday]
            [Apple friday]
            [pear monday]
            [orange tuesday]
        ]
    ";

    let actual: Value = test().run(code)?;
    let expected: Value = test().run(expected)?;
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
fn keep_last_keeps_position_of_first_occurrence() -> Result {
    let code = "[{a:x b:1} {a:y b:2} {a:x b:3}] | uniq-by a --keep-last | to nuon";
    test().run(code).expect_value_eq("[[a, b]; [x, 3], [y, 2]]")
}

#[test]
fn keep_last_preserves_position_with_differing_key_order() -> Result {
    // `expect_value_eq` sorts record columns before comparing, which would hide a
    // regression here, so compare the column order itself instead.
    let code = "[{a: 1, b: 2}, {b: 2, a: 1}] | uniq-by a --keep-last | get 0 | columns";
    test().run(code).expect_value_eq(["b", "a"])
}

#[test]
fn uniq_by_empty() -> Result {
    test()
        .run("[] | uniq-by foo | to nuon")
        .expect_value_eq("[]")
}

#[test]
fn uniq_by_multiple_columns() -> Result {
    let code = "
        [
            [fruit day];
            [apple monday]
            [apple friday]
            [Apple friday]
            [apple monday]
            [pear monday]
            [orange tuesday]
        ]
        | uniq-by fruit day
    ";

    let expected = "
        [
            [fruit day];
            [apple monday]
            [apple friday]
            [Apple friday]
            [pear monday]
            [orange tuesday]
        ]
    ";

    let actual: Value = test().run(code)?;
    let expected: Value = test().run(expected)?;
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
fn table_with_ignore_case() -> Result {
    let code = "
        [
            [origin, people];
            [World, ([
                [name, meal];
                ['Geremias', {plate: 'bitoque', carbs: 100}]
            ])],
            [World, ([
                [name, meal];
                ['Martin', {plate: 'bitoque', carbs: 100}]
            ])],
            [World, ([
                [name, meal];
                ['Geremias', {plate: 'Bitoque', carbs: 100}]
            ])],
        ] | uniq-by people -i
    ";

    let expected = "
        [
            [origin, people];
            [World, ([
                [name, meal];
                ['Geremias', {plate: 'bitoque', carbs: 100}]
            ])],
            [World, ([
                [name, meal];
                ['Martin', {plate: 'bitoque', carbs: 100}]
            ])],
        ]
    ";

    let actual: Value = test().run(code)?;
    let expected: Value = test().run(expected)?;
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
fn missing_parameter() -> Result {
    let err = test().run("[11 22 33] | uniq-by").expect_shell_error()?;
    assert!(matches!(err, ShellError::MissingParameter { .. }));
    Ok(())
}

#[test]
fn wrong_column() -> Result {
    let err = test()
        .run("[[fruit day]; [apple monday] [apple friday]] | uniq-by column1")
        .expect_shell_error()?;

    match err {
        ShellError::CantFindColumn { col_name, .. } => {
            assert_eq!(col_name, "column1");
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn similar_column_suggests_correction() -> Result {
    let err = test()
        .run("[[fruit]; [apple]] | uniq-by ffruit")
        .expect_shell_error()?;

    match err {
        ShellError::DidYouMean { suggestion, .. } => {
            assert_eq!(suggestion, "fruit");
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn non_record_list_errors() -> Result {
    // A cell path applied to a non-record yields the natural `IncompatiblePathAccess`
    // error, matching `group-by`'s behavior.
    let err = test().run("[1 2 2] | uniq-by foo").expect_shell_error()?;
    assert!(matches!(err, ShellError::IncompatiblePathAccess { .. }));
    Ok(())
}

#[test]
fn mixed_list_non_record_errors() -> Result {
    let err = test()
        .run("[{a: 1} 2 3] | uniq-by a")
        .expect_shell_error()?;

    match err {
        ShellError::IncompatiblePathAccess { type_name, .. } => {
            assert_eq!(type_name, "int");
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn record_missing_column_errors() -> Result {
    // The column is present in the first record but missing from a later one,
    // so every element must be checked, not just the first.
    let err = test()
        .run("[{a: 1} {b: 2}] | uniq-by a")
        .expect_shell_error()?;

    match err {
        ShellError::CantFindColumn { col_name, .. } => {
            assert_eq!(col_name, "a");
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn uniq_by_optional_cell_path() -> Result {
    let code = "[{a: 1}, {a: 2, b: 1}, {a: 3, b: 1}, {a: 4}] | uniq-by b? | get a";
    test().run(code).expect_value_eq([1, 2])
}

#[test]
fn uniq_by_closure_with_param() -> Result {
    let code = "[{a: 1, b: 2}, {a: 2, b: 1}, {a: 2, b: 2}] | uniq-by {|r| $r.a + $r.b } | length";
    test().run(code).expect_value_eq(2)
}

#[test]
fn uniq_by_mixed_cell_path_and_closure() -> Result {
    let code = "[{a: 1, b: 2}, {a: 1, b: -2}, {a: 1, b: 3}, {a: 2, b: 2}] | uniq-by a { $in.b * $in.b } | length";
    test().run(code).expect_value_eq(3)
}

#[test]
fn uniq_by_string_variable_names_a_literal_column() -> Result {
    let code = "let c = 'a.b'; [[a.b]; [1] [1] [2]] | uniq-by $c | length";
    test().run(code).expect_value_eq(2)
}

#[test]
fn uniq_by_rejects_non_cell_path_or_closure() -> Result {
    let err = test()
        .run("let x = 123; [1 2 3] | uniq-by $x")
        .expect_shell_error()?;
    assert!(matches!(err, ShellError::TypeMismatch { .. }));
    Ok(())
}

#[test]
fn uniq_by_closure_raises_errors_in_the_input() -> Result {
    let code =
        "[1 2] | each {|x| if $x == 2 { error make {msg: boom} } else { $x } } | uniq-by { 1 }";
    let err = test().run(code).expect_shell_error()?;
    assert_eq!(err.into_inner()?.into_labeled()?.msg, "boom");
    Ok(())
}
