use std::path::{Path, PathBuf};

use indoc::indoc;
use nu_test_support::prelude::*;
use rstest::rstest;
use rusqlite::Connection;

#[track_caller]
fn database_init(dir: impl AsRef<Path>) -> PathBuf {
    let path = dir.as_ref().join("test.db");
    Connection::open(&path)
        .expect("failed to open db")
        .execute_batch(indoc! {"
            CREATE TABLE IF NOT EXISTS test_db (
                name TEXT,
                age INTEGER,
                height REAL,
                serious BOOLEAN,
                created_at DATETIME,
                largest_file INTEGER,
                time_slept INTEGER,
                null_field TEXT,
                data BLOB
            )
        "})
        .expect("failed to create table");
    path
}

#[test]
fn data_types(playground: Playground) -> Result {
    let db = database_init(playground.path());
    let mut tester = test().cwd(playground.path());

    // Add row with our data types
    let []: [(); 0] = tester.run_with_data(
        r#"
                open $in | query db "INSERT INTO test_db VALUES (
                    'nimurod',
                    20,
                    6.0,
                    true,
                    date('2024-03-23T00:15:24-03:00'),
                    72400000,
                    1000000,
                    NULL,
                    x'68656c6c6f'
                )"
            "#,
        db.as_path(),
    )?;

    // Query our table with the row we just added to get its nushell types
    tester
        .run_with_data(
            "
                    open $in
                    | query db 'SELECT * FROM test_db'
                    | first
                    | values
                    | each { describe }
                ",
            db.as_path(),
        )
        .expect_value_eq(
            // Assert data types match.
            // Booleans are mapped to "numeric" due to internal SQLite representations:
            // https://www.sqlite.org/datatype3.html
            // They are simply 1 or 0 in practice,
            // but the column could contain any valid SQLite value
            [
                "string", "int", "float", "int", "string", "int", "int", "nothing", "binary",
            ],
        )
}

#[test]
fn last_strict_empty_query_plan_errors(playground: Playground) -> Result {
    let db = playground.path().join("test.db");
    let conn = Connection::open(&db).expect("failed to open db");
    conn.execute_batch("CREATE TABLE t (a INT);")
        .expect("failed to create tables");
    drop(conn);
    let mut tester = test().cwd(playground.path());

    match tester
        .run_with_data::<Value>("open $in | get t | last -s 1", db.as_path())
        .expect_shell_error()?
    {
        ShellError::AccessEmptyContent { .. } => {}
        err => panic!("expected AccessEmptyContent, got {err:?}"),
    }

    match tester
        .run_with_data::<Value>("open $in | get t | last -s 0", db.as_path())
        .expect_shell_error()?
    {
        ShellError::AccessEmptyContent { .. } => Ok(()),
        err => panic!("expected AccessEmptyContent, got {err:?}"),
    }
}

#[test]
fn ordered_params(playground: Playground) -> Result {
    let db = database_init(playground.path());
    let mut tester = test().cwd(playground.path());

    // Add row with our data types
    let []: [(); 0] = tester.run_with_data(
        r#"
                open $in | query db "INSERT INTO test_db VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)" -p [
                    'nimurod',
                    20,
                    6.0,
                    true,
                    ('2024-03-23T00:15:24-03:00' | into datetime),
                    72.4mb,
                    1ms,
                    null,
                    ("hello" | into binary)
                ]
            "#,
        db.as_path(),
    )?;

    // Query our nu values and types
    tester
            .run_with_data(
                r#"
                    open $in
                    | query db "SELECT * FROM test_db"
                    | first
                    | values
                    | { values: $in, types: ($in | each { describe }) }
                "#,
                db.as_path(),
            )
            .expect_value_eq(test_value! {
                {
                    values: [
                        "nimurod",
                        20,
                        6.0,
                        1,
                        "2024-03-23 00:15:24-03:00",
                        72400000,
                        1000000,
                        (),
                        (Value::test_binary(b"hello")),
                    ],
                    types: ["string", "int", "float", "int", "string", "int", "int", "nothing", "binary"],
                }
            })
}

#[test]
fn named_params(playground: Playground) -> Result {
    let db = database_init(playground.path());
    let mut tester = test().cwd(playground.path());

    // Add row with our data types. query db should support all possible named parameters
    // @-prefixed, $-prefixed, and :-prefixed
    // But :prefix is the "blessed" way to do it, and as such, the only one that's
    // promoted to from a bare word `key: value` property in the record
    // In practice, users should not use @param or $param
    let []: [(); 0] = tester.run_with_data(
            r#"
                open $in | query db "INSERT INTO test_db VALUES (:name, :age, @height, $serious, :created_at, :largest_file, :time_slept, :null_field, :data)" -p {
                    name: 'nimurod',
                    ':age': 20,
                    '@height': 6.0,
                    '$serious': true,
                    created_at: ('2024-03-23T00:15:24-03:00' | into datetime),
                    largest_file: 72.4mb,
                    time_slept: 1ms,
                    null_field: null,
                    data: ("hello" | into binary)
                }
            "#,
            db.as_path(),
        )?;

    // Query our nu values and types
    tester
            .run_with_data(
                r#"
                    open $in
                    | query db "SELECT * FROM test_db"
                    | first
                    | values
                    | { values: $in, types: ($in | each { describe }) }
                "#,
                db.as_path(),
            )
            .expect_value_eq(test_value! {
                {
                    values: [
                        "nimurod",
                        20,
                        6.0,
                        1,
                        "2024-03-23 00:15:24-03:00",
                        72400000,
                        1000000,
                        (),
                        (Value::test_binary(b"hello")),
                    ],
                    types: ["string", "int", "float", "int", "string", "int", "int", "nothing", "binary"],
                }
            })
}

// SQLite reports a statement's errors as its rows are read. A failing INSERT reports on the first
// row, and a failing SELECT reports partway through, after returning some rows.
#[rstest::rstest]
#[case::without_params(
    r#"open $in | query db "INSERT INTO crew (role) VALUES ('captain')""#,
    "NOT NULL constraint failed: crew.name"
)]
#[case::named_params(
    r#"open $in | query db "INSERT INTO crew (role) VALUES (:role)" -p {role: captain}"#,
    "NOT NULL constraint failed: crew.name"
)]
#[case::select_fails_partway(
    r#"open $in | query db "SELECT json(column1) FROM (VALUES ('1'), ('2'), ('x'))""#,
    "malformed JSON"
)]
fn reports_statement_errors(
    #[case] code: &str,
    #[case] expected: &str,
    #[ignore] playground: Playground,
) -> Result {
    let db = playground.path().join("test.db");
    Connection::open(&db)
        .expect("failed to open db")
        .execute_batch("CREATE TABLE crew (name TEXT NOT NULL, role TEXT)")
        .expect("failed to create table");
    let mut tester = test().cwd(playground.path());

    match tester
        .run_with_data::<Value>(code, db.as_path())
        .expect_shell_error()?
    {
        ShellError::Generic(generic) => {
            assert_contains(expected, generic.msg.as_ref());
            Ok(())
        }
        err => Err(err.into()),
    }
}

// `open` reads every table, so its error names the table that failed, whether SQLite fails while
// preparing the table's query or partway through its rows.
#[rstest::rstest]
#[case::rows_fail(
    "INSERT INTO broken (a) VALUES ('[1]'), ('[2]'), ('not json');
     ALTER TABLE broken ADD COLUMN b TEXT AS (json(a)) VIRTUAL;",
    "malformed JSON"
)]
// A virtual table whose module this SQLite build doesn't have, as left by a build that does.
#[case::prepare_fails(
    "DROP TABLE broken;
     PRAGMA writable_schema = ON;
     INSERT INTO sqlite_master (type, name, tbl_name, rootpage, sql)
     VALUES ('table', 'broken', 'broken', 0, 'CREATE VIRTUAL TABLE broken USING no_such_module');",
    "no such module: no_such_module"
)]
fn open_reports_which_table_failed(
    #[case] setup: &str,
    #[case] expected: &str,
    #[ignore] playground: Playground,
) -> Result {
    let db = playground.path().join("test.db");
    let conn = Connection::open(&db).expect("failed to open db");
    conn.execute_batch("CREATE TABLE fine (a TEXT); CREATE TABLE broken (a TEXT);")
        .expect("failed to create tables");
    conn.execute_batch(setup)
        .expect("failed to set up the broken table");
    drop(conn);
    let mut tester = test().cwd(playground.path());

    match tester
        .run_with_data::<Value>("open $in | values | length", db.as_path())
        .expect_shell_error()?
    {
        ShellError::Generic(generic) => {
            assert_eq!(generic.error, "Failed to read table `broken`");
            assert_contains(expected, generic.msg.as_ref());
            Ok(())
        }
        err => Err(err.into()),
    }
}

#[test]
fn first_strict_empty_query_plan_errors(playground: Playground) -> Result {
    let db = playground.path().join("test.db");
    let conn = Connection::open(&db).expect("failed to open db");
    conn.execute_batch("CREATE TABLE t (a INT);")
        .expect("failed to create tables");
    drop(conn);
    let mut tester = test().cwd(playground.path());

    match tester
        .run_with_data::<Value>("open $in | get t | first -s 1", db.as_path())
        .expect_shell_error()?
    {
        ShellError::AccessEmptyContent { .. } => {}
        err => panic!("expected AccessEmptyContent, got {err:?}"),
    }

    match tester
        .run_with_data::<Value>("open $in | get t | first -s 0", db.as_path())
        .expect_shell_error()?
    {
        ShellError::AccessEmptyContent { .. } => Ok(()),
        err => panic!("expected AccessEmptyContent, got {err:?}"),
    }
}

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

#[test]
fn sqlite_select_special_identifiers(playground: Playground) -> Result {
    let path = playground.path().join("identifiers.db");
    let conn = Connection::open(&path).expect("open test database");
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

    let mut tester = test().cwd(playground.path());
    tester
        .run_with_data(
            r#"
                let db = (open $in)
                let table = ($db | get 't]"')
                [
                    ($db | columns)
                    ($table
                        | select "select" "order" "space name" 'double"quote' 'right]bracket' "literal.name" "a, 1 AS injected"
                        | select "a, 1 AS injected" "literal.name" "select" "order" "space name" 'double"quote' 'right]bracket'
                        | get 0)
                    ($table | length)
                ]
            "#,
            path.as_path(),
        )
        .expect_value_eq(json!([
            ["t]\""],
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

#[test]
fn sqlite_select_rowid(playground: Playground) -> Result {
    let path = playground.path().join("rowid.db");
    let conn = Connection::open(&path).expect("open test database");
    conn.execute_batch(
        "
        CREATE TABLE t (a INTEGER, b INTEGER, Id INTEGER);
        INSERT INTO t VALUES (10, 3, 1), (20, 4, 2);
        CREATE TABLE pk (id INTEGER PRIMARY KEY, a INTEGER);
        INSERT INTO pk VALUES (1, 10), (2, 20);
        ",
    )
    .expect("create tables");
    drop(conn);

    let mut tester = test().cwd(playground.path());
    tester
        .run_with_data(
            "
                let db = (open $in)
                [
                    ($db | get t | select rowid a | each {|r| $r} | to nuon)
                    ($db | get t | select -o rowid a | each {|r| $r} | to nuon)
                    ($db | get t | select --ignore-case rowid a | each {|r| $r} | to nuon)
                    ($db | get pk | select rowid a | each {|r| $r} | to nuon)
                ]
            ",
            path.as_path(),
        )
        .expect_value_eq(["[[rowid, a]; [1, 10], [2, 20]]"; 4])
}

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

#[rstest]
#[case::read_table("open test.db | get test_db | length")]
#[case::query("open test.db | query db 'SELECT * FROM test_db'")]
#[case::schema("open test.db | schema")]
#[case::query_opened_outside("$db | query db 'SELECT * FROM test_db'")]
#[case::schema_opened_outside("$db | schema")]
#[case::write("[[name]; [a]] | into sqlite test.db --table-name test_db")]
#[nu_test_support::test]
fn waiting_for_a_locked_database_can_be_interrupted(
    #[case] command: &str,
    #[ignore] playground: Playground,
) -> Result {
    let lock = Connection::open(database_init(playground.path())).expect("failed to open db");
    lock.execute_batch("BEGIN EXCLUSIVE")
        .expect("failed to lock db");

    let code = format!(
        "
            let db = open test.db
            let job = job spawn {{
                'started' | job send 0
                try {{ {command} | ignore }} finally {{ 'ended' | job send 0 }}
            }}
            let started = job recv --timeout 10sec
            sleep 200ms
            let still_waiting = $job in (job list | get id)
            job kill $job
            [$started $still_waiting (job recv --timeout 10sec)]
        "
    );

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(("started", true, "ended"))
}

/// Two tables that share all their column names, with one author who has no books.
fn library_init(dir: impl AsRef<Path>) {
    Connection::open(dir.as_ref().join("test.db"))
        .expect("failed to open db")
        .execute_batch(indoc! {"
            CREATE TABLE authors (id INTEGER, name TEXT, info JSON);
            CREATE TABLE books (id INTEGER, name TEXT, info JSON, author INTEGER);
            INSERT INTO authors VALUES (1, 'Ursula', '{\"born\": 1929}'), (2, 'Nobody', NULL);
            INSERT INTO books VALUES (10, 'The Dispossessed', '{\"pages\": 341}', 1);
        "})
        .expect("failed to create tables");
}

#[test]
fn join_keeps_columns_that_share_a_name(playground: Playground) -> Result {
    library_init(playground.path());
    test()
        .cwd(playground.path())
        .run(
            "
                open test.db
                | query db 'SELECT * FROM authors LEFT JOIN books ON books.author = authors.id ORDER BY authors.id'
            ",
        )
        .expect_value_eq([
            test_record! {
                "id" => 1,
                "name" => "Ursula",
                // The declared JSON type still applies to both columns.
                "info" => test_record! { "born" => 1929 },
                "id_1" => 10,
                "name_1" => "The Dispossessed",
                "info_1" => test_record! { "pages" => 341 },
                "author" => 1,
            },
            test_record! {
                "id" => 2,
                "name" => "Nobody",
                "info" => (),
                "id_1" => (),
                "name_1" => (),
                "info_1" => (),
                "author" => (),
            },
        ])
}

#[rstest]
#[case::positional("'SELECT ? AS x, ? AS x' --params [1 2]")]
#[case::named("'SELECT :a AS x, :b AS x' --params {a: 1, b: 2}")]
#[nu_test_support::test]
fn repeated_column_name_with_params(#[case] args: &str) -> Result {
    test()
        .run(format!("stor open | query db {args}"))
        .expect_value_eq([test_record! { "x" => 1, "x_1" => 2 }])
}

#[test]
fn repeated_column_name_skips_names_in_use() -> Result {
    test()
        .run("stor open | query db 'SELECT 1 AS x, 2 AS x, 3 AS x_1'")
        .expect_value_eq([test_record! { "x" => 1, "x_2" => 2, "x_1" => 3 }])
}
