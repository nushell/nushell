use nu_test_support::prelude::*;

#[test]
fn stor_insert_create_infers_columns_from_the_first_row() -> Result {
    let code = "
        [[id title active]; [1 'one' true] [2 'two' false]]
        | each { $in }
        | stor insert --create -t stor_inferred
        | query db 'PRAGMA table_info(stor_inferred)'
        | each { |col| [$col.name $col.type] }
        | flatten
    ";
    test()
        .run(code)
        .expect_value_eq(vec!["id", "INTEGER", "title", "TEXT", "active", "BOOLEAN"])
}

#[test]
fn stor_insert_create_appends_without_replacing_a_table() -> Result {
    let code = r#"
        let table_name = 'insert-"quoted"'
        { 'a"b': 1, payload: { n: 2 } } | stor insert --create -t $table_name | ignore
        stor insert --create -t ($table_name | str upcase) -d { 'a"b': 3, payload: { n: 4 } }
        | query db 'SELECT "a""b" FROM "insert-""quoted""" ORDER BY "a""b"'
        | get 'a"b'
    "#;
    test().run(code).expect_value_eq(vec![1, 3])
}

#[test]
fn stor_insert_create_checks_for_a_table_before_rejecting_empty_records() -> Result {
    let code = "
        let missing = (try { {} | stor insert --create -t stor_empty_record } catch {|e| $e.msg })
        stor create -t stor_empty_record -c {x: int} | ignore
        let existing = (try { {} | stor insert --create -t stor_empty_record } catch {|e| $e.msg })
        let insert = (try { {} | stor insert -t stor_empty_record } catch {|e| $e.msg })
        [($missing == 'Failed to create table') ($existing == $insert)]
    ";
    test().run(code).expect_value_eq([true, true])
}

// Run the transaction in its own process so it can't affect other stor tests.
#[test]
#[deps(NU)]
fn stor_insert_create_reuses_an_existing_temp_table_in_a_transaction() -> Result {
    let code = r#"nu -n -c '
        # A table called pragma_table_list must not shadow the schema lookup.
        {x: 1} | stor insert --create -t pragma_table_list | ignore
        stor open | query db "CREATE TEMP TABLE existing (payload TEXT)"
        stor open | query db "BEGIN"
        {payload: (1..3)} | stor insert --create -t existing
        stor open | query db "COMMIT"
        let rows = (stor open | query db "SELECT * FROM temp.existing")
        let created = (stor open | query db "SELECT * FROM sqlite_master WHERE name = ?1" -p [existing])
        [($rows | length) ($created | length)] | to json -r
    ' | from json"#;
    test().run(code).expect_value_eq([1, 0])
}

#[test]
#[deps(NU)]
fn stor_insert_create_can_read_from_stor_in_nested_values() -> Result {
    let code = r#"nu -n -c '
        {x: 3} | stor insert --create -t data | ignore
        {snapshot: {db: (stor open), rows: (stor open).data, app: (tui context {db: (stor open)})}}
        | stor insert --create -t snapshots
        | query db "SELECT json(snapshot) AS snapshot FROM snapshots"
        | get 0.snapshot
    ' | from json | [$in.db.data.0.x $in.rows.0.x $in.app.context.db.data.0.x]"#;
    test().run(code).expect_value_eq([3, 3, 3])
}

#[test]
fn stor_insert_preserves_custom_scalar_json() -> Result {
    let code = "
        stor create -t stor_versions -c {v: jsonb} | ignore
        {v: ('1.2.3' | into semver)} | stor insert -t stor_versions
        | query db 'SELECT json_valid(v) AS valid FROM stor_versions'
        | get 0.valid
    ";
    test().run(code).expect_value_eq(1)
}

#[test]
fn stor_insert_keeps_rows_before_a_conversion_error(playground: Playground) -> Result {
    let code = "
        {x: 1} | into sqlite source.db
        stor create -t stor_partial -c {v: str} | ignore
        try { [{v: ok} {v: (open source.db).missing}] | stor insert -t stor_partial | ignore }
        stor open | query db 'SELECT v FROM stor_partial' | get v
    ";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(["ok"])
}

#[test]
fn stor_insert_create_preserves_writable_views() -> Result {
    let code = "
        stor create -t stor_view_rows -c {x: int} | ignore
        stor open | query db 'CREATE VIEW stor_target AS SELECT * FROM stor_view_rows'
        stor open | query db 'CREATE TRIGGER stor_view_insert INSTEAD OF INSERT ON stor_target
            BEGIN INSERT INTO stor_view_rows VALUES (new.x); END'
        {x: 5} | stor insert --create -t stor_target
        | query db 'SELECT x FROM stor_view_rows'
        | get 0.x
    ";
    test().run(code).expect_value_eq(5)
}

#[test]
fn stor_insert_without_create_still_requires_a_table() -> Result {
    test()
        .run("{id: 1} | stor insert -t missing_stor_insert_table")
        .expect_shell_error()?;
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

#[test]
fn stor_commands_quote_special_table_and_column_identifiers() -> Result {
    let code = r#"
        let tbl = 'my-table-"quoted"'
        stor create -t $tbl -c {'a-b': int, 'col"q': str} | ignore
        stor insert -t $tbl -d {'a-b': 1, 'col"q': 'first'} | ignore
        stor update -t $tbl -u {'col"q': 'updated'} | ignore
        let res = (stor open | query db 'SELECT "a-b", "col""q" FROM "my-table-""quoted"""')
        stor delete -t $tbl | ignore
        let remaining = (stor open | query db 'SELECT COUNT(*) AS remaining FROM sqlite_master WHERE name = ?1' -p [$tbl])
        [($res | get 0.'col"q') ($remaining | get 0.remaining)]
    "#;
    test().run(code).expect_value_eq(Value::test_list(vec![
        Value::test_string("updated"),
        Value::test_int(0),
    ]))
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

#[test]
fn stor_import_empty_file_errors_and_keeps_existing_data(playground: Playground) -> Result {
    let empty = playground.path().join("empty.sqlite");
    std::fs::write(&empty, b"").unwrap();
    let empty_db = empty.to_string_lossy().into_owned();

    let err = test()
        .env("EMPTY_DB", empty_db.clone())
        .run::<Value>("stor import --file-name $env.EMPTY_DB")
        .expect_error()?;
    assert_contains("Not a SQLite file", &err.to_string());

    let code = "
        stor create --table-name stor_import_empty_table --columns { id: int };
        stor insert -t stor_import_empty_table --data-record { id: 1 };
        try { stor import --file-name $env.EMPTY_DB };
        char newline | save -f $env.EMPTY_DB;
        try { stor import --file-name $env.EMPTY_DB };
        stor open | query db 'select id from stor_import_empty_table' | get 0.id
    ";

    test()
        .env("EMPTY_DB", empty_db)
        .run(code)
        .expect_value_eq(1i64)
}

#[test]
fn stor_open_table_cell_path_optional_and_casing() -> Result {
    let code = "
        stor create --table-name stor_cell_path_table --columns { id: int };
        stor insert -t stor_cell_path_table -d { id: 1 };
        let t = (stor open).stor_cell_path_table;
        [$t.missing? $t.ID!] | to nuon
    ";

    test().run(code).expect_value_eq("[[null], [1]]")
}
