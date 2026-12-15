use crate::database::{MEMORY_DB, SQLiteDatabase, get_shared_mem_conn, quote_sqlite_identifier};
use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;
use rusqlite::Connection;
use std::fmt::Write;

#[derive(Clone)]
pub struct StorCreate;

impl Command for StorCreate {
    fn name(&self) -> &str {
        "stor create"
    }

    fn signature(&self) -> Signature {
        Signature::build("stor create")
            .input_output_types(vec![(Type::Nothing, Type::table())])
            .required_named(
                "table-name",
                SyntaxShape::String,
                "Name of the table you want to create.",
                Some('t'),
            )
            .required_named(
                "columns",
                SyntaxShape::record(),
                "A record of column names and datatypes.",
                Some('c'),
            )
            .allow_variants_without_examples(true)
            .category(Category::Database)
    }

    fn description(&self) -> &str {
        "Create a table in the in-memory sqlite database."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["sqlite", "storing", "table"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Create an in-memory sqlite database with specified table name, column names, and column data types",
                example: "stor create --table-name nudb --columns {bool1: bool, int1: int, float1: float, str1: str, datetime1: datetime}",
                result: None,
            },
            Example {
                description: "Create an in-memory sqlite database with a json column",
                example: "stor create --table-name files_with_md --columns {file: str, metadata: jsonb}",
                result: None,
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let span = call.head;
        let table_name: Option<String> = call.get_flag(engine_state, stack, "table-name")?;
        let columns: Option<Record> = call.get_flag(engine_state, stack, "columns")?;

        let conn = get_shared_mem_conn()?;
        process(table_name, span, &conn, columns)?;

        let db = Box::new(SQLiteDatabase::new(
            std::path::Path::new(MEMORY_DB),
            engine_state.signals().clone(),
        ));
        Ok(Value::custom(db, span).into_pipeline_data())
    }
}

fn process(
    table_name: Option<String>,
    span: Span,
    conn: &Connection,
    columns: Option<Record>,
) -> Result<(), ShellError> {
    if table_name.is_none() {
        return Err(ShellError::MissingParameter {
            param_name: "requires at table name".into(),
            span,
        });
    }
    let new_table_name = table_name.unwrap_or("table".into());
    let quoted_table_name = quote_sqlite_identifier(&new_table_name);
    match columns {
        Some(record) => {
            let mut create_stmt = format!("CREATE TABLE {quoted_table_name} ( ");
            for (column_name, column_datatype) in record {
                let quoted_col = quote_sqlite_identifier(&column_name);
                match column_datatype.coerce_str()?.to_lowercase().as_ref() {
                    "int" => {
                        write!(create_stmt, "{quoted_col} INTEGER, ")
                            .expect("writing to a String is infallible");
                    }
                    "float" => {
                        write!(create_stmt, "{quoted_col} REAL, ")
                            .expect("writing to a String is infallible");
                    }
                    "str" => {
                        write!(create_stmt, "{quoted_col} VARCHAR(255), ")
                            .expect("writing to a String is infallible");
                    }

                    "bool" => {
                        write!(create_stmt, "{quoted_col} BOOLEAN, ")
                            .expect("writing to a String is infallible");
                    }
                    "datetime" => {
                        write!(
                            create_stmt,
                            "{quoted_col} DATETIME DEFAULT(STRFTIME('%Y-%m-%d %H:%M:%f', 'NOW')), "
                        )
                        .expect("writing to a String is infallible");
                    }
                    "json" => {
                        write!(create_stmt, "{quoted_col} JSON, ")
                            .expect("writing to a String is infallible");
                    }
                    "jsonb" => {
                        write!(create_stmt, "{quoted_col} JSONB, ")
                            .expect("writing to a String is infallible");
                    }

                    _ => {
                        return Err(ShellError::UnsupportedInput {
                            msg: "Unsupported column data type. Please use: int, float, str, bool, datetime, json, jsonb".into(),
                            input: format!("{column_datatype:?}"),
                            msg_span: column_datatype.span(),
                            input_span: column_datatype.span(),
                        });
                    }
                }
            }
            if create_stmt.ends_with(", ") {
                create_stmt.pop();
                create_stmt.pop();
            }
            create_stmt.push_str(" )");

            // dbg!(&create_stmt);

            conn.execute(&create_stmt, []).map_err(|err| {
                ShellError::Generic(GenericError::new_internal(
                    "Failed to open SQLite connection to the in-memory SQLite databasefrom create.",
                    err.to_string(),
                ))
            })?;
        }
        None => {
            return Err(ShellError::MissingParameter {
                param_name: "requires at least one column".into(),
                span,
            });
        }
    };
    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StorCreate)
    }

    #[test]
    fn test_process_with_valid_parameters() {
        let table_name = Some("test_table".to_string());
        let span = Span::test_data();
        let conn = get_shared_mem_conn().expect("Test was unable to get shared connection.");
        let mut columns = Record::new();
        columns.insert(
            "int_column".to_string(),
            Value::test_string("int".to_string()),
        );

        let result = process(table_name, span, &conn, Some(columns));

        assert!(result.is_ok());
    }

    #[test]
    fn test_process_with_missing_table_name() {
        let table_name = None;
        let span = Span::test_data();
        let conn = get_shared_mem_conn().expect("Test was unable to get shared connection.");
        let mut columns = Record::new();
        columns.insert(
            "int_column".to_string(),
            Value::test_string("int".to_string()),
        );

        let result = process(table_name, span, &conn, Some(columns));

        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("requires at table name")
        );
    }

    #[test]
    fn test_process_with_missing_columns() {
        let table_name = Some("test_table".to_string());
        let span = Span::test_data();
        let conn = get_shared_mem_conn().expect("Test was unable to get shared connection.");

        let result = process(table_name, span, &conn, None);

        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("requires at least one column")
        );
    }

    #[test]
    fn test_process_with_unsupported_column_data_type() {
        let table_name = Some("test_table".to_string());
        let span = Span::test_data();
        let conn = get_shared_mem_conn().expect("Test was unable to get shared connection.");
        let mut columns = Record::new();
        let column_datatype = "bogus_data_type".to_string();
        columns.insert(
            "column0".to_string(),
            Value::test_string(column_datatype.clone()),
        );

        let result = process(table_name, span, &conn, Some(columns));

        assert!(result.is_err());

        let expected_err = ShellError::UnsupportedInput {
            msg: "Unsupported column data type. Please use: int, float, str, bool, datetime, json, jsonb".into(),
            input: format!("{:?}", column_datatype.clone()),
            msg_span: Span::test_data(),
            input_span: Span::test_data(),
        };
        assert_eq!(result.unwrap_err().to_string(), expected_err.to_string());
    }

    #[test]
    fn test_stor_commands_quote_special_table_and_column_identifiers() -> nu_test_support::Result {
        use nu_test_support::TestResultExt;

        let code = r#"
            let tbl = 'my-table-"quoted"'
            stor create -t $tbl -c {'a-b': int, 'col"q': str} | ignore
            stor insert -t $tbl -d {'a-b': 1, 'col"q': 'first'} | ignore
            stor update -t $tbl -u {'col"q': 'updated'} | ignore
            let res = (stor open | query db 'SELECT "a-b", "col""q" FROM "my-table-""quoted"""')
            stor delete -t $tbl | ignore
            $res | get 0.'col"q'
        "#;
        nu_test_support::test().run(code).expect_value_eq("updated")
    }
}
