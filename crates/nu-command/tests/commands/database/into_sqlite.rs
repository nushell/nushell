use nu_protocol::DateTime;
use nu_protocol::{Span, Value, ast::PathMember, casing::Casing, engine::EngineState, record};
use nu_test_support::prelude::*;
use rand::{
    SeedableRng,
    distr::{Alphanumeric, SampleString, StandardUniform},
    prelude::*,
    random_range,
    rngs::{StdRng, SysRng},
};
use std::{io::Write, path::Path};

#[test]
fn into_sqlite_schema(playground: Playground) -> Result {
    let testdb = make_sqlite_db(
        playground.path(),
        r#"[
                [somebool, someint, somefloat, somefilesize, someduration, somedate, somestring, somebinary];
                [true, 1, 2.0, 1kb, 1sec, "2023-09-10 11:30:00", "foo", ("binary" | into binary)],
                [false, 2, 3.0, 2mb, 4wk, "2020-09-10 12:30:00", "bar", ("wut" | into binary)],
            ]"#,
    )?;

    let conn = rusqlite::Connection::open(testdb).unwrap();
    let mut stmt = conn.prepare("SELECT * FROM pragma_table_info(?1)").unwrap();

    let actual_rows: Vec<_> = stmt
        .query_and_then(["main"], |row| -> rusqlite::Result<_, rusqlite::Error> {
            let name: String = row.get("name").unwrap();
            let col_type: String = row.get("type").unwrap();
            Ok((name, col_type))
        })
        .unwrap()
        .map(|row| row.unwrap())
        .collect();

    let expected_rows = vec![
        ("somebool".into(), "BOOLEAN".into()),
        ("someint".into(), "INTEGER".into()),
        ("somefloat".into(), "REAL".into()),
        ("somefilesize".into(), "INTEGER".into()),
        ("someduration".into(), "BIGINT".into()),
        ("somedate".into(), "TEXT".into()),
        ("somestring".into(), "TEXT".into()),
        ("somebinary".into(), "BLOB".into()),
    ];

    assert_eq!(expected_rows, actual_rows);
    Ok(())
}

#[test]
fn into_sqlite_quotes_table_and_column_identifiers(playground: Playground) -> Result {
    let db_path = playground.path().join("special.db");
    let () = test().run_with_data(
        r#"let db = $in; [{'a`b': 1, 'col"q': 'ok'}] | into sqlite $db -t "t'1]""#,
        db_path.clone(),
    )?;

    let conn = rusqlite::Connection::open(db_path).expect("open test database");
    let (number, text): (i64, String) = conn
        .query_row(r#"SELECT "a`b", "col""q" FROM "t'1]""#, [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .expect("select from quoted table");
    assert_eq!(number, 1);
    assert_eq!(text, "ok");
    Ok(())
}

#[test]
fn into_sqlite_reuses_tables_with_different_case(playground: Playground) -> Result {
    let code = "
        {a: 1} | into sqlite case.db -t Foo
        {a: 2} | into sqlite case.db -t foo
        open case.db | query db 'SELECT a FROM Foo ORDER BY a' | get a
    ";
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq([1, 2])
}

#[test]
fn into_sqlite_rejects_nested_stor_reads_and_rolls_back() -> Result {
    let code = "
        stor create -t Into_Stor_Snapshots -c {snapshot: jsonb} | ignore
        let err = (try {
            [{snapshot: {x: 1}} {snapshot: {db: (stor open)}}]
            | into sqlite $env.STOR_PATH -t into_stor_snapshots
        } catch {|e| $e.msg })
        let rows = (stor open | query db 'SELECT * FROM Into_Stor_Snapshots')
        [($err == 'Cannot read from stor during an in-memory SQLite import') ($rows | is-empty)]
    ";
    test()
        .env("STOR_PATH", nu_command::MEMORY_DB)
        .run(code)
        .expect_value_eq([true, true])
}

/// The insert statement is reused, but only for rows with the same columns in the same order.
#[test]
fn into_sqlite_rows_with_changing_columns(playground: Playground) -> Result {
    let db_path = playground.path().join("changing.db");
    let () = test().run_with_data(
        "let db = $in; [{a: 1, b: 2} {b: 3, a: 4} {a: 5} {b: 6}] | into sqlite $db",
        db_path.clone(),
    )?;

    let conn = rusqlite::Connection::open(db_path).expect("open test database");
    let mut stmt = conn
        .prepare("SELECT a, b FROM main")
        .expect("prepare select");
    let rows: Vec<(Option<i64>, Option<i64>)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query rows")
        .collect::<std::result::Result<_, _>>()
        .expect("read rows");
    assert_eq!(
        rows,
        vec![
            (Some(1), Some(2)),
            (Some(4), Some(3)),
            (Some(5), None),
            (None, Some(6)),
        ]
    );
    Ok(())
}

#[test]
fn into_sqlite_values(playground: Playground) -> Result {
    insert_test_rows(
        playground.path(),
        r#"[
                [somebool, someint, somefloat, somefilesize, someduration, somedate, somestring, somebinary, somenull];
                [true, 1, 2.0, 1kb, 1sec, "2023-09-10T11:30:00-00:00", "foo", ("binary" | into binary), 1],
                [false, 2, 3.0, 2mb, 4wk, "2020-09-10T12:30:00-00:00", "bar", ("wut" | into binary), null],
            ]"#,
        None,
        vec![
            TestRow(
                true,
                1,
                2.0,
                1000,
                1000000000,
                DateTime::parse_rfc3339("2023-09-10T11:30:00-00:00").unwrap(),
                "foo".into(),
                b"binary".to_vec(),
                rusqlite::types::Value::Integer(1),
            ),
            TestRow(
                false,
                2,
                3.0,
                2000000,
                2419200000000000,
                DateTime::parse_rfc3339("2020-09-10T12:30:00-00:00").unwrap(),
                "bar".into(),
                b"wut".to_vec(),
                rusqlite::types::Value::Null,
            ),
        ],
    )
}

/// When we create a new table, we use the first row to infer the schema of the
/// table. In the event that a column is null, we can't know what type the row
/// should be, so we just assume TEXT.
#[test]
fn into_sqlite_values_first_column_null(playground: Playground) -> Result {
    let expected = vec![
        TestRow(
            false,
            2,
            3.0,
            2000000,
            2419200000000000,
            DateTime::parse_rfc3339("2020-09-10T12:30:00-00:00").unwrap(),
            "bar".into(),
            b"wut".to_vec(),
            rusqlite::types::Value::Null,
        ),
        TestRow(
            true,
            1,
            2.0,
            1000,
            1000000000,
            DateTime::parse_rfc3339("2023-09-10T11:30:00-00:00").unwrap(),
            "foo".into(),
            b"binary".to_vec(),
            rusqlite::types::Value::Text("1".into()),
        ),
    ];

    let testdb_path = make_sqlite_db(
        playground.path(),
        r#"[
                [somebool, someint, somefloat, somefilesize, someduration, somedate, somestring, somebinary, somenull];
                [false, 2, 3.0, 2mb, 4wk, "2020-09-10T12:30:00-00:00", "bar", ("wut" | into binary), null],
                [true, 1, 2.0, 1kb, 1sec, "2023-09-10T11:30:00-00:00", "foo", ("binary" | into binary), 1],
            ]"#,
    )?;

    let conn = rusqlite::Connection::open(testdb_path).unwrap();
    let mut stmt = conn.prepare("SELECT * FROM main;").unwrap();
    let actual_rows: Vec<_> = stmt
        .query_and_then([], |row| TestRow::try_from(row))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();

    assert_eq!(expected, actual_rows);
    Ok(())
}

/// If the DB / table already exist, then the insert should end up with the
/// right data types no matter if the first row is null or not.
#[test]
fn into_sqlite_values_first_column_null_preexisting_db(playground: Playground) -> Result {
    insert_test_rows(
        playground.path(),
        r#"[
                [somebool, someint, somefloat, somefilesize, someduration, somedate, somestring, somebinary, somenull];
                [true, 1, 2.0, 1kb, 1sec, "2023-09-10T11:30:00-00:00", "foo", ("binary" | into binary), 1],
                [false, 2, 3.0, 2mb, 4wk, "2020-09-10T12:30:00-00:00", "bar", ("wut" | into binary), null],
            ]"#,
        None,
        vec![
            TestRow(
                true,
                1,
                2.0,
                1000,
                1000000000,
                DateTime::parse_rfc3339("2023-09-10T11:30:00-00:00").unwrap(),
                "foo".into(),
                b"binary".to_vec(),
                rusqlite::types::Value::Integer(1),
            ),
            TestRow(
                false,
                2,
                3.0,
                2000000,
                2419200000000000,
                DateTime::parse_rfc3339("2020-09-10T12:30:00-00:00").unwrap(),
                "bar".into(),
                b"wut".to_vec(),
                rusqlite::types::Value::Null,
            ),
        ],
    )?;

    insert_test_rows(
        playground.path(),
        r#"[
                [somebool, someint, somefloat, somefilesize, someduration, somedate, somestring, somebinary, somenull];
                [true, 3, 5.0, 3.1mb, 1wk, "2020-09-10T12:30:00-00:00", "baz", ("huh" | into binary), null],
                [true, 3, 5.0, 3.1mb, 1wk, "2020-09-10T12:30:00-00:00", "baz", ("huh" | into binary), 3],
            ]"#,
        None,
        vec![
            TestRow(
                true,
                1,
                2.0,
                1000,
                1000000000,
                DateTime::parse_rfc3339("2023-09-10T11:30:00-00:00").unwrap(),
                "foo".into(),
                b"binary".to_vec(),
                rusqlite::types::Value::Integer(1),
            ),
            TestRow(
                false,
                2,
                3.0,
                2000000,
                2419200000000000,
                DateTime::parse_rfc3339("2020-09-10T12:30:00-00:00").unwrap(),
                "bar".into(),
                b"wut".to_vec(),
                rusqlite::types::Value::Null,
            ),
            TestRow(
                true,
                3,
                5.0,
                3100000,
                604800000000000,
                DateTime::parse_rfc3339("2020-09-10T12:30:00-00:00").unwrap(),
                "baz".into(),
                b"huh".to_vec(),
                rusqlite::types::Value::Null,
            ),
            TestRow(
                true,
                3,
                5.0,
                3100000,
                604800000000000,
                DateTime::parse_rfc3339("2020-09-10T12:30:00-00:00").unwrap(),
                "baz".into(),
                b"huh".to_vec(),
                rusqlite::types::Value::Integer(3),
            ),
        ],
    )
}

/// Opening a preexisting database should append to it
#[test]
fn into_sqlite_existing_db_append(playground: Playground) -> Result {
    let testdir = playground.path();
    let testdb_path = testdir.join("test.db");

    // create a new DB with only one row
    let () = test().cwd(testdir).run_with_data(
        r#"let db = $in; [
                [somebool, someint, somefloat, somefilesize, someduration, somedate, somestring, somebinary, somenull];
                [true, 1, 2.0, 1kb, 1sec, "2023-09-10T11:30:00-00:00", "foo", ("binary" | into binary), null],
            ] | into sqlite $db"#,
        testdb_path.clone(),
    )?;

    let expected = vec![TestRow(
        true,
        1,
        2.0,
        1000,
        1000000000,
        DateTime::parse_rfc3339("2023-09-10T11:30:00-00:00").unwrap(),
        "foo".into(),
        b"binary".to_vec(),
        rusqlite::types::Value::Null,
    )];
    let conn = rusqlite::Connection::open(&testdb_path).unwrap();
    let mut stmt = conn.prepare("SELECT * FROM main;").unwrap();
    let actual_rows: Vec<_> = stmt
        .query_and_then([], |row| TestRow::try_from(row))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    assert_eq!(expected, actual_rows);

    // open the same DB again and write one row
    let () = test().cwd(testdir).run_with_data(
        r#"let db = $in; [
                [somebool, someint, somefloat, somefilesize, someduration, somedate, somestring, somebinary, somenull];
                [false, 2, 3.0, 2mb, 4wk, "2020-09-10T12:30:00-00:00", "bar", ("wut" | into binary), null],
            ] | into sqlite $db"#,
        testdb_path.clone(),
    )?;

    let expected = vec![
        TestRow(
            true,
            1,
            2.0,
            1000,
            1000000000,
            DateTime::parse_rfc3339("2023-09-10T11:30:00-00:00").unwrap(),
            "foo".into(),
            b"binary".to_vec(),
            rusqlite::types::Value::Null,
        ),
        TestRow(
            false,
            2,
            3.0,
            2000000,
            2419200000000000,
            DateTime::parse_rfc3339("2020-09-10T12:30:00-00:00").unwrap(),
            "bar".into(),
            b"wut".to_vec(),
            rusqlite::types::Value::Null,
        ),
    ];
    let conn = rusqlite::Connection::open(testdb_path).unwrap();
    let mut stmt = conn.prepare("SELECT * FROM main;").unwrap();
    let actual_rows: Vec<_> = stmt
        .query_and_then([], |row| TestRow::try_from(row))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();

    assert_eq!(expected, actual_rows);
    Ok(())
}

/// Test inserting a good number of randomly generated rows to test an actual
/// streaming pipeline instead of a simple value
#[test]
fn into_sqlite_big_insert(playground: Playground) -> Result {
    let engine_state = EngineState::new();
    // don't serialize closures
    let serialize_types = false;
    const NUM_ROWS: usize = 10_000;
    const NUON_FILE_NAME: &str = "data.nuon";
    let nuon_path = playground.empty_file(NUON_FILE_NAME)?;

    let mut expected_rows = Vec::new();
    let mut nuon_file = std::fs::OpenOptions::new()
        .write(true)
        .open(&nuon_path)
        .unwrap();

    // write the header
    for row in std::iter::repeat_with(TestRow::random).take(NUM_ROWS) {
        let mut value: Value = row.clone().into();

        // HACK: Convert to a string to get around this: https://github.com/nushell/nushell/issues/9186
        value
            .upsert_cell_path(
                &[PathMember::String {
                    val: "somedate".into(),
                    span: Span::test_data(),
                    optional: false,
                    casing: Casing::Sensitive,
                }],
                Box::new(|dateval| Value::string(dateval.coerce_string().unwrap(), dateval.span())),
            )
            .unwrap();

        let nuon = nuon::to_nuon(
            &engine_state,
            &value,
            nuon::ToNuonConfig::default()
                .span(Some(Span::test_data()))
                .serialize_types(serialize_types),
        )
        .unwrap()
            + nu_utils::consts::LINE_SEPARATOR_STR;

        nuon_file.write_all(nuon.as_bytes()).unwrap();
        expected_rows.push(row);
    }

    let testdir = playground.path();
    let testdb_path = testdir.join("test.db");
    let () = test().cwd(testdir).run_with_data(
        "let db = $in; open --raw data.nuon | lines | each { from nuon } | into sqlite $db",
        testdb_path.clone(),
    )?;

    let conn = rusqlite::Connection::open(testdb_path).unwrap();
    let mut stmt = conn.prepare("SELECT * FROM main;").unwrap();
    let actual_rows: Vec<_> = stmt
        .query_and_then([], |row| TestRow::try_from(row))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();

    assert_eq!(expected_rows, actual_rows);
    Ok(())
}

/// empty in, empty out
#[test]
fn into_sqlite_empty(playground: Playground) -> Result {
    insert_test_rows(
        playground.path(),
        "[]",
        Some("SELECT * FROM sqlite_schema;"),
        vec![],
    )
}

#[derive(Debug, PartialEq, Clone)]
struct TestRow(
    bool,
    i64,
    f64,
    i64,
    i64,
    DateTime,
    std::string::String,
    std::vec::Vec<u8>,
    rusqlite::types::Value,
);

impl TestRow {
    pub fn random() -> Self {
        StdRng::try_from_rng(&mut SysRng)
            .expect("OS RNG unavailable")
            .sample(StandardUniform)
    }
}

impl From<TestRow> for Value {
    fn from(row: TestRow) -> Self {
        Value::record(
            record! {
                "somebool" => Value::bool(row.0, Span::test_data()),
                "someint" => Value::int(row.1, Span::test_data()),
                "somefloat" => Value::float(row.2, Span::test_data()),
                "somefilesize" => Value::filesize(row.3, Span::test_data()),
                "someduration" => Value::duration(row.4, Span::test_data()),
                "somedate" => Value::date(row.5, Span::test_data()),
                "somestring" => Value::string(row.6, Span::test_data()),
                "somebinary" => Value::binary(row.7, Span::test_data()),
                "somenull" => Value::nothing(Span::test_data()),
            },
            Span::test_data(),
        )
    }
}

impl TryFrom<&rusqlite::Row<'_>> for TestRow {
    type Error = rusqlite::Error;

    fn try_from(row: &rusqlite::Row) -> Result<Self, Self::Error> {
        let somebool: bool = row.get("somebool").unwrap();
        let someint: i64 = row.get("someint").unwrap();
        let somefloat: f64 = row.get("somefloat").unwrap();
        let somefilesize: i64 = row.get("somefilesize").unwrap();
        let someduration: i64 = row.get("someduration").unwrap();
        // Dates are stored as the text `2023-09-10 11:30:00.5+00:00`.
        let somedate_text: String = row.get("somedate").unwrap();
        let somedate = somedate_text.parse::<DateTime>().unwrap();
        let somestring: String = row.get("somestring").unwrap();
        let somebinary: Vec<u8> = row.get("somebinary").unwrap();
        let somenull: rusqlite::types::Value = row.get("somenull").unwrap();

        Ok(TestRow(
            somebool,
            someint,
            somefloat,
            somefilesize,
            someduration,
            somedate,
            somestring,
            somebinary,
            somenull,
        ))
    }
}

impl Distribution<TestRow> for StandardUniform {
    fn sample<R>(&self, rng: &mut R) -> TestRow
    where
        R: rand::RngExt + ?Sized,
    {
        let dt = DateTime::from_unix_millis(random_range(0..2324252554000), jiff::tz::Offset::UTC)
            .unwrap();

        let rand_string = Alphanumeric.sample_string(rng, 10);

        // limit the size of the numbers to work around
        // https://github.com/nushell/nushell/issues/10612
        let filesize = random_range(-1024..=1024);
        let duration = random_range(-1024..=1024);

        TestRow(
            rng.random(),
            rng.random(),
            rng.random(),
            filesize,
            duration,
            dt,
            rand_string,
            rng.random::<u64>().to_be_bytes().to_vec(),
            rusqlite::types::Value::Null,
        )
    }
}

fn make_sqlite_db(testdir: &Path, nu_table: &str) -> Result<std::path::PathBuf> {
    let testdb_path = testdir.join("test.db");

    let () = test().cwd(testdir).run_with_data(
        format!("let db = $in; {nu_table} | into sqlite $db"),
        testdb_path.clone(),
    )?;

    Ok(testdb_path)
}

fn insert_test_rows(
    testdir: &Path,
    nu_table: &str,
    sql_query: Option<&str>,
    expected: Vec<TestRow>,
) -> Result {
    let sql_query = sql_query.unwrap_or("SELECT * FROM main;");
    let testdb = make_sqlite_db(testdir, nu_table)?;

    let conn = rusqlite::Connection::open(testdb).unwrap();
    let mut stmt = conn.prepare(sql_query).unwrap();

    let actual_rows: Vec<_> = stmt
        .query_and_then([], |row| TestRow::try_from(row))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();

    assert_eq!(expected, actual_rows);
    Ok(())
}

#[test]
fn test_auto_conversion(playground: Playground) -> Result {
    let raw = "{a_record:{foo:bar,baz:quux},a_list:[1,2,3],a_table:[[a,b];[0,1],[2,3]]}";
    let db = playground.path().join("filename.db");
    let () = test().cwd(playground.path()).run_with_data(
        format!("let db = $in; {raw} | into sqlite $db -t my_table"),
        db,
    )?;
    test()
        .cwd(playground.path())
        .run("open filename.db | get my_table.0 | to nuon --raw")
        .expect_value_eq(raw)
}

#[cfg(not(windows))]
#[test]
#[deps(NU)]
fn into_sqlite_expands_tilde_in_path(playground: Playground) -> Result {
    let result: CompleteResult = test()
        .cwd(playground.path())
        .env("HOME", playground.path())
        .run_with_data(
            "nu -n -c $in | complete",
            "[[a]; [1]] | into sqlite ~/tilde.db; let p = '~/var.db'; [[a]; [1]] | into sqlite $p",
        )?;

    assert_eq!(result.exit_code, 0, "stderr: {}", result.stderr);
    assert!(playground.path().join("tilde.db").exists());
    assert!(playground.path().join("var.db").exists());
    Ok(())
}
