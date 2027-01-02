use nu_protocol::shell_error::ErrorSite;
use nu_test_support::prelude::*;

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
fn stor_create_reports_sqlite_error_at_command() -> Result {
    let code = "stor create -t stor_duplicate_table -c {id: int} | ignore;
                stor create -t stor_duplicate_table -c {id: int}";
    let mut tester = test();
    let err = tester.run(code).expect_shell_error()?;
    let ShellError::Generic(err) = err else {
        panic!("expected a SQLite error, got {err:?}");
    };
    let ErrorSite::Span(span) = err.site else {
        panic!("expected the command span, got {err:?}");
    };
    assert_eq!(tester.engine_state.get_span_contents(span), b"stor create");
    assert_contains("Failed to create SQLite table", &err.error);
    assert_contains("already exists", &err.msg);
    Ok(())
}

#[test]
fn stor_update_reports_sqlite_error_at_command() -> Result {
    let mut tester = test();
    let err = tester
        .run("stor update -t missing_update_table -u {id: 1}")
        .expect_shell_error()?;
    let ShellError::Generic(err) = err else {
        panic!("expected a SQLite error, got {err:?}");
    };
    let ErrorSite::Span(span) = err.site else {
        panic!("expected the command span, got {err:?}");
    };
    assert_eq!(tester.engine_state.get_span_contents(span), b"stor update");
    assert_contains("Failed to update SQLite table", &err.error);
    assert_contains("no such table", &err.msg);
    Ok(())
}

#[test]
fn stor_delete_reports_sqlite_error_at_command() -> Result {
    let mut tester = test();
    let err = tester
        .run("stor delete -t missing_delete_table")
        .expect_shell_error()?;
    let ShellError::Generic(err) = err else {
        panic!("expected a SQLite error, got {err:?}");
    };
    let ErrorSite::Span(span) = err.site else {
        panic!("expected the command span, got {err:?}");
    };
    assert_eq!(tester.engine_state.get_span_contents(span), b"stor delete");
    assert_contains("Failed to delete from SQLite table", &err.error);
    assert_contains("no such table", &err.msg);
    Ok(())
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
fn stor_import_reports_sqlite_error_at_file_name(playground: Playground) -> Result {
    let corrupt = playground.path().join("corrupt.sqlite");
    std::fs::write(&corrupt, b"not a sqlite db!".repeat(40)).unwrap();

    let mut tester = test().env("CORRUPT_DB", corrupt.to_string_lossy().into_owned());
    let err = tester
        .run("stor import --file-name $env.CORRUPT_DB")
        .expect_shell_error()?;
    let ShellError::Generic(err) = err else {
        panic!("expected a SQLite error, got {err:?}");
    };
    let ErrorSite::Span(span) = err.site else {
        panic!("expected the file name span, got {err:?}");
    };
    assert_eq!(
        tester.engine_state.get_span_contents(span),
        b"--file-name $env.CORRUPT_DB"
    );
    assert_contains("Failed to import SQLite database", &err.error);
    assert_contains("not a database", &err.msg);
    Ok(())
}

#[test]
fn stor_export_reports_sqlite_error_at_file_name(playground: Playground) -> Result {
    let existing = playground.path().join("existing.sqlite");
    std::fs::write(&existing, b"not a sqlite database").unwrap();

    let mut tester = test().env("EXISTING_DB", existing.to_string_lossy().into_owned());
    let err = tester
        .run("stor export --file-name $env.EXISTING_DB")
        .expect_shell_error()?;
    let ShellError::Generic(err) = err else {
        panic!("expected a SQLite error, got {err:?}");
    };
    let ErrorSite::Span(span) = err.site else {
        panic!("expected the file name span, got {err:?}");
    };
    assert_eq!(
        tester.engine_state.get_span_contents(span),
        b"--file-name $env.EXISTING_DB"
    );
    assert_contains("Failed to export SQLite database", &err.error);
    assert_contains("not a database", &err.msg);
    Ok(())
}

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
