use crate::database::{MEMORY_DB, SQLiteDatabase, get_shared_mem_conn, values_to_sql};
use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;
use rusqlite::{Connection, params_from_iter};

#[derive(Clone)]
pub struct StorInsert;

impl Command for StorInsert {
    fn name(&self) -> &str {
        "stor insert"
    }

    fn signature(&self) -> Signature {
        Signature::build("stor insert")
            .input_output_types(vec![
                (Type::Nothing, Type::table()),
                (Type::record(), Type::table()),
                (Type::table(), Type::table()),
                // FIXME Type::Any input added to disable pipeline input type checking, as run-time checks can raise undesirable type errors
                // which aren't caught by the parser. see https://github.com/nushell/nushell/pull/14922 for more details
                (Type::Any, Type::table()),
            ])
            .required_named(
                "table-name",
                SyntaxShape::String,
                "Name of the table you want to insert into.",
                Some('t'),
            )
            .named(
                "data-record",
                SyntaxShape::record(),
                "A record of column names and column values to insert into the specified table. Takes precedence over pipeline input.",
                Some('d'),
            )
            .allow_variants_without_examples(true)
            .category(Category::Database)
    }

    fn description(&self) -> &str {
        "Insert information into a specified table in the in-memory sqlite database."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["sqlite", "storing", "table", "saving"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Insert a row from a record of column names and values.",
                example: "stor create --table-name insert_record --columns {bool1: bool, int1: int, float1: float, str1: str}; \
                          stor insert --table-name insert_record --data-record {bool1: true, int1: 5, float1: 1.1, str1: fdncred}; \
                          stor open | query db 'select int1 from insert_record' | get int1.0",
                result: Some(Value::test_int(5)),
            },
            Example {
                description: "Insert a row piped in as a record.",
                example: "stor create --table-name insert_pipe --columns {int1: int, str1: str}; \
                          {int1: 5, str1: nushell} | stor insert --table-name insert_pipe; \
                          stor open | query db 'select str1 from insert_pipe' | get str1.0",
                result: Some(Value::test_string("nushell")),
            },
            Example {
                description: "Insert every row of a table with one command.",
                example: "stor create --table-name insert_rows --columns {b: bool, i: int}; \
                          [[b i]; [true 5] [false 8]] | stor insert --table-name insert_rows; \
                          stor open | query db 'select i from insert_rows' | get i",
                result: Some(Value::test_list(vec![
                    Value::test_int(5),
                    Value::test_int(8),
                ])),
            },
            Example {
                description: "Insert file records and aggregate them with SQL.",
                example: "stor create --table-name insert_files --columns {file: str, size: int}; \
                          [[file size]; [a.txt 10] [b.txt 20]] | stor insert --table-name insert_files; \
                          stor open | query db 'select sum(size) as total from insert_files' | get total.0",
                result: Some(Value::test_int(30)),
            },
            Example {
                description: "Records stored in a jsonb column come back as nu records.",
                example: "stor create --table-name insert_docs --columns {file: str, meta: jsonb}; \
                          {file: a.txt, meta: {lines: 3, tags: [x y]}} | stor insert --table-name insert_docs; \
                          stor open | query db 'select meta from insert_docs' | get meta.0 | to nuon",
                result: Some(Value::test_string("{lines: 3, tags: [x, y]}")),
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let span = call.head;
        let table_name: Option<String> = call.get_flag(engine_state, stack, "table-name")?;
        let data_record: Option<Record> = call.get_flag(engine_state, stack, "data-record")?;

        let records = handle(span, data_record, input)?;

        let conn = get_shared_mem_conn()?;
        for record in records {
            process(engine_state, table_name.clone(), span, &conn, record)?;
        }

        let db = Box::new(SQLiteDatabase::new(
            std::path::Path::new(MEMORY_DB),
            engine_state.signals().clone(),
        ));
        Ok(Value::custom(db, span).into_pipeline_data())
    }
}

fn handle(
    span: Span,
    data_record: Option<Record>,
    input: PipelineData,
) -> Result<Vec<Record>, ShellError> {
    // The flag wins over the input: the first statement of a block receives the block's
    // input implicitly, so `each {|r| stor insert -t t -d $r }` gets both.
    if let Some(record) = data_record {
        return Ok(vec![record]);
    }

    // Handle the input types
    let values = match input {
        PipelineData::Empty => {
            return Err(ShellError::MissingParameter {
                param_name: "requires a table or a record".into(),
                span,
            });
        }
        PipelineData::ListStream(stream, ..) => stream.into_iter().collect::<Vec<_>>(),
        PipelineData::Value(Value::List { vals, .. }, ..) => vals.into_owned(),
        PipelineData::Value(val, ..) => vec![val],
        _ => {
            return Err(ShellError::OnlySupportsThisInputType {
                exp_input_type: "list or record".into(),
                wrong_type: "".into(),
                dst_span: span,
                src_span: span,
            });
        }
    };

    values
        .into_iter()
        .map(|val| match val {
            Value::Record { val, .. } => Ok(val.into_owned()),
            other => Err(ShellError::OnlySupportsThisInputType {
                exp_input_type: "record".into(),
                wrong_type: other.get_type().to_string(),
                dst_span: span,
                src_span: other.span(),
            }),
        })
        .collect()
}

fn process(
    engine_state: &EngineState,
    table_name: Option<String>,
    span: Span,
    conn: &Connection,
    record: Record,
) -> Result<(), ShellError> {
    if table_name.is_none() {
        return Err(ShellError::MissingParameter {
            param_name: "requires at table name".into(),
            span,
        });
    }
    let new_table_name = table_name.unwrap_or("table".into());

    let mut create_stmt = format!("INSERT INTO {new_table_name} (");
    let mut column_placeholders: Vec<String> = Vec::new();

    let cols = record.columns();
    cols.for_each(|col| {
        column_placeholders.push(col.to_string());
    });

    create_stmt.push_str(&column_placeholders.join(", "));

    // Values are set as placeholders.
    create_stmt.push_str(") VALUES (");
    let mut value_placeholders: Vec<String> = Vec::new();
    for (index, _) in record.columns().enumerate() {
        value_placeholders.push(format!("?{}", index + 1));
    }
    create_stmt.push_str(&value_placeholders.join(", "));
    create_stmt.push(')');

    // dbg!(&create_stmt);

    // Get the params from the passed values
    let params = values_to_sql(engine_state, record.values().cloned(), span)?;

    conn.execute(&create_stmt, params_from_iter(params))
        .map_err(|err| {
            ShellError::Generic(GenericError::new_internal(
                "Failed to insert using the SQLite connection to the in-memory database from insert.rs.",
                err.to_string(),
            ))
        })?;
    Ok(())
}

#[cfg(test)]
mod test {
    use nu_protocol::DateTime;

    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StorInsert)
    }

    #[test]
    fn test_process_with_simple_parameters() {
        let conn = get_shared_mem_conn().expect("Test was unable to get shared connection.");
        let create_stmt = "CREATE TABLE test_process_with_simple_parameters (
            int_column INTEGER,
            real_column REAL,
            str_column VARCHAR(255),
            bool_column BOOLEAN,
            date_column DATETIME DEFAULT(STRFTIME('%Y-%m-%d %H:%M:%f', 'NOW'))
        )";

        conn.execute(create_stmt, [])
            .expect("Failed to create table as part of test.");
        let table_name = Some("test_process_with_simple_parameters".to_string());
        let span = Span::test_data();
        let mut columns = Record::new();
        columns.insert("int_column".to_string(), Value::test_int(42));
        columns.insert("real_column".to_string(), Value::test_float(3.1));
        columns.insert(
            "str_column".to_string(),
            Value::test_string("SimpleString".to_string()),
        );
        columns.insert("bool_column".to_string(), Value::test_bool(true));
        columns.insert(
            "date_column".to_string(),
            Value::test_date(
                DateTime::parse_rfc3339("2021-12-30T00:00:00+00:00")
                    .expect("Date string should parse."),
            ),
        );

        let result = process(&EngineState::new(), table_name, span, &conn, columns);

        assert!(result.is_ok());
    }

    #[test]
    fn test_process_string_with_space() {
        let conn = get_shared_mem_conn().expect("Test was unable to get shared connection.");
        let create_stmt = "CREATE TABLE test_process_string_with_space (
            str_column VARCHAR(255)
        )";

        conn.execute(create_stmt, [])
            .expect("Failed to create table as part of test.");
        let table_name = Some("test_process_string_with_space".to_string());
        let span = Span::test_data();
        let mut columns = Record::new();
        columns.insert(
            "str_column".to_string(),
            Value::test_string("String With Spaces".to_string()),
        );

        let result = process(&EngineState::new(), table_name, span, &conn, columns);

        assert!(result.is_ok());
    }

    #[test]
    fn test_no_errors_when_string_too_long() {
        let conn = get_shared_mem_conn().expect("Test was unable to get shared connection.");
        let create_stmt = "CREATE TABLE test_errors_when_string_too_long (
            str_column VARCHAR(8)
        )";

        conn.execute(create_stmt, [])
            .expect("Failed to create table as part of test.");
        let table_name = Some("test_errors_when_string_too_long".to_string());
        let span = Span::test_data();
        let mut columns = Record::new();
        columns.insert(
            "str_column".to_string(),
            Value::test_string("ThisIsALongString".to_string()),
        );

        let result = process(&EngineState::new(), table_name, span, &conn, columns);
        // SQLite uses dynamic typing, making any length acceptable for a varchar column
        assert!(result.is_ok());
    }

    #[test]
    fn test_no_errors_when_param_is_wrong_type() {
        let conn = get_shared_mem_conn().expect("Test was unable to get shared connection.");
        let create_stmt = "CREATE TABLE test_errors_when_param_is_wrong_type (
            int_column INT
        )";

        conn.execute(create_stmt, [])
            .expect("Failed to create table as part of test.");
        let table_name = Some("test_errors_when_param_is_wrong_type".to_string());
        let span = Span::test_data();
        let mut columns = Record::new();
        columns.insert(
            "int_column".to_string(),
            Value::test_string("ThisIsTheWrongType".to_string()),
        );

        let result = process(&EngineState::new(), table_name, span, &conn, columns);
        // SQLite uses dynamic typing, making any type acceptable for a column
        assert!(result.is_ok());
    }

    #[test]
    fn test_errors_when_column_doesnt_exist() {
        let conn = get_shared_mem_conn().expect("Test was unable to get shared connection.");
        let create_stmt = "CREATE TABLE test_errors_when_column_doesnt_exist (
            int_column INT
        )";

        conn.execute(create_stmt, [])
            .expect("Failed to create table as part of test.");
        let table_name = Some("test_errors_when_column_doesnt_exist".to_string());
        let span = Span::test_data();
        let mut columns = Record::new();
        columns.insert(
            "not_a_column".to_string(),
            Value::test_string("ThisIsALongString".to_string()),
        );

        let result = process(&EngineState::new(), table_name, span, &conn, columns);

        assert!(result.is_err());
    }

    #[test]
    fn test_errors_when_table_doesnt_exist() {
        let conn = get_shared_mem_conn().expect("Test was unable to get shared connection.");

        let table_name = Some("test_errors_when_table_doesnt_exist".to_string());
        let span = Span::test_data();
        let mut columns = Record::new();
        columns.insert(
            "str_column".to_string(),
            Value::test_string("ThisIsALongString".to_string()),
        );

        let result = process(&EngineState::new(), table_name, span, &conn, columns);

        assert!(result.is_err());
    }

    #[test]
    fn test_insert_json() {
        let conn = get_shared_mem_conn().expect("Test was unable to get shared connection.");

        let create_stmt = "CREATE TABLE test_insert_json (
            json_field JSON,
            jsonb_field JSONB 
        )";

        conn.execute(create_stmt, [])
            .expect("Failed to create table as part of test.");

        let mut record = Record::new();
        record.insert("x", Value::test_int(89));
        record.insert("y", Value::test_int(12));
        record.insert(
            "z",
            Value::test_list(vec![
                Value::test_string("hello"),
                Value::test_string("goodbye"),
            ]),
        );

        let mut row = Record::new();
        row.insert("json_field", Value::test_record(record.clone()));
        row.insert("jsonb_field", Value::test_record(record));

        let result = process(
            &EngineState::new(),
            Some("test_insert_json".to_owned()),
            Span::test_data(),
            &conn,
            row,
        );

        assert!(result.is_ok());
    }
}
