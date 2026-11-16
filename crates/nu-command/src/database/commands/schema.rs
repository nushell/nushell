use super::super::SQLiteDatabase;
use crate::database::{
    OpenedConnection,
    values::definitions::{db_row::DbRow, db_table::DbTable},
};
use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;
use rusqlite::Connection;

#[derive(Clone)]
pub struct SchemaDb;

impl Command for SchemaDb {
    fn name(&self) -> &str {
        "schema"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![(Type::Any, Type::Any)])
            .category(Category::Database)
    }

    fn description(&self) -> &str {
        "Show the schema of a SQLite database."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Count the columns of a table created in memory.",
                example: "stor create -t schema_a -c {name: str, age: int}; stor open | schema | get tables.schema_a.columns | length",
                result: Some(Value::test_int(2)),
            },
            Example {
                description: "List the column names and SQLite types of an in-memory table.",
                example: "stor create -t schema_b -c {id: int, label: str, active: bool}; stor open | schema | get tables.schema_b.columns | select name type",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "name" => Value::test_string("id"),
                        "type" => Value::test_string("INTEGER"),
                    }),
                    Value::test_record(record! {
                        "name" => Value::test_string("label"),
                        "type" => Value::test_string("VARCHAR(255)"),
                    }),
                    Value::test_record(record! {
                        "name" => Value::test_string("active"),
                        "type" => Value::test_string("BOOLEAN"),
                    }),
                ])),
            },
            Example {
                description: "Read a single column name from the schema.",
                example: "stor create -t schema_c -c {id: int}; stor open | schema | get tables.schema_c.columns.0.name",
                result: Some(Value::test_string("id")),
            },
        ]
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["database", "info", "SQLite"]
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let span = call.head;

        let sqlite_db = SQLiteDatabase::try_from_pipeline(input, span)?;
        let conn = open_sqlite_db_connection(&sqlite_db, span)?;
        let tables = sqlite_db.get_tables(&conn).map_err(|e| {
            ShellError::Generic(GenericError::new(
                "Error reading tables",
                e.to_string(),
                span,
            ))
        })?;

        let mut tables_record = Record::new();
        for table in tables {
            let column_info = get_table_columns(&sqlite_db, &conn, &table, span)?;
            let constraint_info = get_table_constraints(&sqlite_db, &conn, &table, span)?;
            let foreign_key_info = get_table_foreign_keys(&sqlite_db, &conn, &table, span)?;
            let index_info = get_table_indexes(&sqlite_db, &conn, &table, span)?;

            tables_record.push(
                table.name,
                Value::record(
                    record! {
                        "columns" => Value::list(column_info, span),
                        "constraints" => Value::list(constraint_info, span),
                        "foreign_keys" => Value::list(foreign_key_info, span),
                        "indexes" => Value::list(index_info, span),
                    },
                    span,
                ),
            );
        }

        let record = record! { "tables" => Value::record(tables_record, span) };

        // TODO: add views and triggers

        Ok(PipelineData::value(Value::record(record, span), None))
    }
}

fn open_sqlite_db_connection(
    db: &SQLiteDatabase,
    span: Span,
) -> Result<OpenedConnection, ShellError> {
    db.open_connection(span).map_err(|e| {
        ShellError::Generic(GenericError::new("Error opening file", e.to_string(), span))
    })
}

fn get_table_columns(
    db: &SQLiteDatabase,
    conn: &Connection,
    table: &DbTable,
    span: Span,
) -> Result<Vec<Value>, ShellError> {
    let columns = db.get_columns(conn, table).map_err(|e| {
        ShellError::Generic(GenericError::new(
            "Error getting database columns",
            e.to_string(),
            span,
        ))
    })?;

    // a record of column name = column value
    let mut column_info = vec![];
    for t in columns {
        column_info.push(Value::record(
            t.fields()
                .into_iter()
                .zip(t.columns())
                .map(|(k, v)| (k, Value::string(v, span)))
                .collect(),
            span,
        ));
    }

    Ok(column_info)
}

fn get_table_constraints(
    db: &SQLiteDatabase,
    conn: &Connection,
    table: &DbTable,
    span: Span,
) -> Result<Vec<Value>, ShellError> {
    let constraints = db.get_constraints(conn, table).map_err(|e| {
        ShellError::Generic(GenericError::new(
            "Error getting DB constraints",
            e.to_string(),
            span,
        ))
    })?;
    let mut constraint_info = vec![];
    for constraint in constraints {
        constraint_info.push(Value::record(
            constraint
                .fields()
                .into_iter()
                .zip(constraint.columns())
                .map(|(k, v)| (k, Value::string(v, span)))
                .collect(),
            span,
        ));
    }

    Ok(constraint_info)
}

fn get_table_foreign_keys(
    db: &SQLiteDatabase,
    conn: &Connection,
    table: &DbTable,
    span: Span,
) -> Result<Vec<Value>, ShellError> {
    let foreign_keys = db.get_foreign_keys(conn, table).map_err(|e| {
        ShellError::Generic(GenericError::new(
            "Error getting DB Foreign Keys",
            e.to_string(),
            span,
        ))
    })?;
    let mut foreign_key_info = vec![];
    for fk in foreign_keys {
        foreign_key_info.push(Value::record(
            fk.fields()
                .into_iter()
                .zip(fk.columns())
                .map(|(k, v)| (k, Value::string(v, span)))
                .collect(),
            span,
        ));
    }

    Ok(foreign_key_info)
}

fn get_table_indexes(
    db: &SQLiteDatabase,
    conn: &Connection,
    table: &DbTable,
    span: Span,
) -> Result<Vec<Value>, ShellError> {
    let indexes = db.get_indexes(conn, table).map_err(|e| {
        ShellError::Generic(GenericError::new(
            "Error getting DB Indexes",
            e.to_string(),
            span,
        ))
    })?;
    let mut index_info = vec![];
    for index in indexes {
        index_info.push(Value::record(
            index
                .fields()
                .into_iter()
                .zip(index.columns())
                .map(|(k, v)| (k, Value::string(v, span)))
                .collect(),
            span,
        ));
    }

    Ok(index_info)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(SchemaDb)
    }
}
