use nu_test_support::prelude::*;

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_select_hyphenated_column() -> Result {
    test()
        .run(r#"
            stor open | query db 'CREATE TABLE stor_select_hyphen (a INTEGER, b INTEGER, "a-b" INTEGER)'
            stor open | query db 'INSERT INTO stor_select_hyphen VALUES (10, 3, 999)'
            stor open | get stor_select_hyphen | select "a-b" | get 0
        "#)
        .expect_value_eq(json!({"a-b": 999}))
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_select_optional_columns() -> Result {
    test()
        .run("
            stor create -t stor_select_optional -c {a: int}
            stor open | query db 'INSERT INTO stor_select_optional VALUES (10), (20)'
            [
                (stor open | get stor_select_optional | select a missing? | each {|row| $row} | to nuon)
                (stor open | get stor_select_optional | select -o a missing | each {|row| $row} | to nuon)
            ]
        ")
        .expect_value_eq(["[[a, missing]; [10, null], [20, null]]"; 2])
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_select_special_identifiers(playground: Playground) -> Result {
    let path = playground.path().join("identifiers.db");
    let conn = rusqlite::Connection::open(&path).expect("open test database");
    conn.execute_batch(
        r#"
        CREATE TABLE "t]""" (
            "select", "order", "space name", "double""quote", "right]bracket",
            "literal.name", "a, 1 AS injected"
        );
        INSERT INTO "t]""" VALUES (1, 2, 3, 4, 5, 6, 7);
        "#,
    )
    .expect("create table with quoted identifiers");
    drop(conn);

    test()
        .env("SELECT_DB", path.to_string_lossy().into_owned())
        .run(r#"
            let table = (open $env.SELECT_DB | get 't]"')
            [
                ($table
                    | select "select" "order" "space name" 'double"quote' 'right]bracket' "literal.name" "a, 1 AS injected"
                    | select "a, 1 AS injected" "literal.name" "select" "order" "space name" 'double"quote' 'right]bracket'
                    | get 0)
                ($table | length)
            ]
        "#)
        .expect_value_eq(json!([
            {
                "a, 1 AS injected": 7,
                "literal.name": 6,
                "select": 1,
                "order": 2,
                "space name": 3,
                "double\"quote": 4,
                "right]bracket": 5
            },
            1
        ]))
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_select_nested_row_and_insensitive_paths() -> Result {
    test()
        .run(
            "
            stor create -t stor_select_paths -c {Id: int, data: jsonb}
            stor insert -t stor_select_paths -d {Id: 1, data: {name: first}}
            stor insert -t stor_select_paths -d {Id: 2, data: {name: second}}
            [
                (stor open | get stor_select_paths | select data.name data.missing? | get 0)
                (stor open | get stor_select_paths | select 1 Id | get 0)
                (stor open | get stor_select_paths | select --ignore-case id | get 0)
            ]
        ",
        )
        .expect_value_eq(json!([
            {"data.name": "first", "data.missing": null},
            {"Id": 2},
            {"id": 1}
        ]))
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_select_required_column_is_missing() -> Result {
    let err = test()
        .run(
            "
            stor create -t stor_select_required -c {a: int}
            stor insert -t stor_select_required -d {a: 10}
            stor open | get stor_select_required | select missing | get 0
        ",
        )
        .expect_shell_error()?;
    assert!(matches!(err, ShellError::CantFindColumn { col_name, .. } if col_name == "missing"));
    Ok(())
}

#[test]
fn stor_insert() -> Result {
    let code = r#"
        stor create --table-name stor_insert_table --columns { id: int, value: str };
        stor insert -t stor_insert_table --data-record {
            id: 1
            value: "'Initial value'"
        };
        stor open | query db 'select value from stor_insert_table' | get 0.value
    "#;

    test().run(code).expect_value_eq("'Initial value'")
}

#[test]
fn stor_update_with_quote() -> Result {
    let code = r#"
        stor create --table-name stor_update_table --columns { id: int, value: str };
        stor insert -t stor_update_table --data-record {
            id: 1
            value: "'Initial value'"
        };
        stor update -t stor_update_table --where-clause 'id = 1' --update-record {
            id: 1
            value: "This didn't work, but should now."
        };
        stor open | query db 'select value from stor_update_table' | get 0.value
    "#;

    test()
        .run(code)
        .expect_value_eq("This didn't work, but should now.")
}

// The first statement of a block receives the block's input, so these calls get both that
// input and the record flag. The flag wins.
#[test]
fn stor_insert_data_record_in_block() -> Result {
    let code = "
        stor create --table-name stor_insert_block_table --columns { a: int };
        [{a: 1} {a: 2}] | each {|r| stor insert -t stor_insert_block_table -d $r };
        stor open | query db 'select a from stor_insert_block_table' | get a
    ";

    test().run(code).expect_value_eq([1, 2])
}

#[test]
fn stor_update_update_record_in_block() -> Result {
    let code = "
        stor create --table-name stor_update_block_table --columns { a: int };
        stor insert -t stor_update_block_table -d {a: 1};
        {a: 9} | do { stor update -t stor_update_block_table -u {a: 2} };
        stor open | query db 'select a from stor_update_block_table' | get a
    ";

    test().run(code).expect_value_eq([2])
}

// `stor import` hands the path to sqlite, which resolves a relative one against the process
// working directory. The test harness does not keep that in sync with `$env.PWD`, so these
// tests use an absolute path inside the playground rather than setting `cwd`.
#[test]
fn stor_import_missing_file_errors(playground: Playground) -> Result {
    let missing = playground.path().join("missing.sqlite");

    test()
        .env("MISSING_DB", missing.to_string_lossy().into_owned())
        .run::<Value>("stor import --file-name $env.MISSING_DB")
        .expect_error_code_eq("nu::shell::io::file_not_found")
}

#[test]
fn stor_import_missing_file_keeps_existing_data(playground: Playground) -> Result {
    let missing = playground.path().join("missing.sqlite");
    let code = "
        stor create --table-name stor_import_table --columns { id: int };
        stor insert -t stor_import_table --data-record { id: 1 };
        try { stor import --file-name $env.MISSING_DB };
        stor open | query db 'select id from stor_import_table' | get 0.id
    ";

    test()
        .env("MISSING_DB", missing.to_string_lossy().into_owned())
        .run(code)
        .expect_value_eq(1i64)
}
