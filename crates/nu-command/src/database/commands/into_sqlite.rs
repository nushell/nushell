use crate::{
    MEMORY_DB,
    database::values::sqlite::{
        OpenedConnection, open_sqlite_db, quote_sqlite_identifier, values_to_sql,
    },
};
use itertools::Itertools;
use nu_engine::command_prelude::*;
use nu_protocol::{Signals, shell_error::generic::GenericError};
use std::{borrow::Cow, path::Path};

pub const DEFAULT_TABLE_NAME: &str = "main";

#[derive(Clone)]
pub struct IntoSqliteDb;

impl Command for IntoSqliteDb {
    fn name(&self) -> &str {
        "into sqlite"
    }

    fn signature(&self) -> Signature {
        Signature::build("into sqlite")
            .category(Category::Conversions)
            .input_output_types(vec![
                (Type::table(), Type::Nothing),
                (Type::record(), Type::Nothing),
            ])
            .allow_variants_without_examples(true)
            .required(
                "file-name",
                SyntaxShape::Filepath,
                "Specify the filename to save the database to.",
            )
            .named(
                "table-name",
                SyntaxShape::String,
                "Specify table name to store the data in.",
                Some('t'),
            )
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        operate(engine_state, stack, call, input)
    }

    fn description(&self) -> &str {
        "Convert table into a SQLite database."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["convert", "database"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Convert ls entries into a SQLite database with 'main' as the table name.",
                example: "ls | into sqlite my_ls.db",
                result: None,
            },
            Example {
                description: "Convert ls entries into a SQLite database with 'my_table' as the table name.",
                example: "ls | into sqlite my_ls.db -t my_table",
                result: None,
            },
            Example {
                description: "Convert table literal into a SQLite database with 'main' as the table name.",
                example: "[[name]; [-----] [someone] [=====] [somename] ['(((((']] | into sqlite filename.db",
                result: None,
            },
            Example {
                description: "Insert a single record into a SQLite database.",
                example: "{ foo: bar, baz: quux } | into sqlite filename.db",
                result: None,
            },
            Example {
                description: "Insert data that contains records, lists or tables, that will be stored as JSONB columns
These columns will be automatically turned back into nu objects when read directly via cell-path",
                example: "{a_record: {foo: bar, baz: quux}, a_list: [1 2 3], a_table: [[a b]; [0 1] [2 3]]} | into sqlite filename.db -t my_table
(open filename.db).my_table.0.a_list",
                result: Some(Value::test_list(vec![
                    Value::test_int(1),
                    Value::test_int(2),
                    Value::test_int(3)
                ]))
            }
        ]
    }
}

struct Table {
    conn: OpenedConnection,
    table_name: String,
    span: Span,
}

impl Table {
    pub fn new(
        db_path: &Spanned<String>,
        table_name: Option<Spanned<String>>,
        engine_state: &EngineState,
        stack: &Stack,
    ) -> Result<Self, nu_protocol::ShellError> {
        let table_name = table_name
            .map(|table_name| table_name.item)
            .unwrap_or_else(|| DEFAULT_TABLE_NAME.to_string());

        let span = db_path.span;
        let db_path: Cow<'_, Path> = match db_path.item.as_str() {
            MEMORY_DB => Cow::Borrowed(Path::new(&db_path.item)),
            item => {
                let cwd = engine_state.cwd(Some(stack))?;
                Cow::Owned(nu_path::expand_path_with(item, cwd, true))
            }
        };

        // create the sqlite database table
        let conn = open_sqlite_db(&db_path, span, engine_state.signals())?;

        Ok(Self {
            conn,
            table_name,
            span,
        })
    }

    pub fn name(&self) -> &String {
        &self.table_name
    }

    fn try_init(
        &mut self,
        engine_state: &EngineState,
        record: &Record,
    ) -> Result<rusqlite::Transaction<'_>, nu_protocol::ShellError> {
        let first_row_null = record.values().any(Value::is_nothing);
        let columns = get_columns_with_sqlite_types(record, self.span)?;

        let table_count: i64 = self
            .conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1;",
                [self.name()],
                |row| row.get(0),
            )
            .map_err(|err| {
                ShellError::Generic(GenericError::new(
                    format!("{err:#?}"),
                    format!("{err:#?}"),
                    self.span,
                ))
            })?;

        if table_count == 0 {
            create_table(
                engine_state,
                &self.conn,
                self.name(),
                columns,
                first_row_null,
                self.span,
            )?;
        }

        self.conn.transaction().map_err(|err| {
            ShellError::Generic(GenericError::new(
                "Failed to open transaction",
                err.to_string(),
                self.span,
            ))
        })
    }
}

/// Infer the schema from the first record only when SQLite cannot resolve the table.
pub(crate) fn create_table_if_missing(
    engine_state: &EngineState,
    conn: &rusqlite::Connection,
    table_name: &str,
    record: &Record,
    span: Span,
) -> Result<(), ShellError> {
    // An unqualified INSERT can also resolve to a temporary table or writable view.
    let exists = conn
        .prepare(&format!(
            "PRAGMA table_list({})",
            quote_sqlite_identifier(table_name)
        ))
        .and_then(|mut statement| statement.exists([]))
        .map_err(|err| {
            ShellError::Generic(GenericError::new(
                "Failed to check for table",
                err.to_string(),
                span,
            ))
        })?;
    if exists {
        return Ok(());
    }

    if record.is_empty() {
        return Err(ShellError::Generic(GenericError::new(
            "Failed to create table",
            "Cannot create table without columns",
            span,
        )));
    }

    create_table(
        engine_state,
        conn,
        table_name,
        get_columns_with_sqlite_types(record, span)?,
        record.values().any(Value::is_nothing),
        span,
    )
}

fn create_table(
    engine_state: &EngineState,
    conn: &rusqlite::Connection,
    table_name: &str,
    columns: Vec<(String, &'static str)>,
    first_row_null: bool,
    span: Span,
) -> Result<(), ShellError> {
    if first_row_null {
        let _ = nu_protocol::write_all_and_flush(
            "Warning: The first row contains a null value, which has an \
unknown SQL type. Null values will be assumed to be TEXT columns. \
If this is undesirable, you can create the table first with your desired schema.\n",
            &mut engine_state.job_output_writer(std::io::stderr()),
            "stderr",
            Some(span),
            engine_state.signals(),
        );
    }

    let create_statement = format!(
        "CREATE TABLE {} ({})",
        quote_sqlite_identifier(table_name),
        columns
            .into_iter()
            .map(|(col_name, sql_type)| format!("{col_name} {sql_type}"))
            .join(", ")
    );
    conn.execute(&create_statement, []).map_err(|err| {
        ShellError::Generic(GenericError::new(
            "Failed to create table",
            err.to_string(),
            span,
        ))
    })?;
    Ok(())
}

fn operate(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
    input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let span = call.head;
    let file_name: Spanned<String> = call.req(engine_state, stack, 0)?;
    let table_name: Option<Spanned<String>> = call.get_flag(engine_state, stack, "table-name")?;
    let table = Table::new(&file_name, table_name, engine_state, stack)?;
    Ok(action(engine_state, input, table, span, engine_state.signals())?.into_pipeline_data())
}

fn action(
    engine_state: &EngineState,
    input: PipelineData,
    table: Table,
    span: Span,
    signals: &Signals,
) -> Result<Value, ShellError> {
    match input {
        PipelineData::ListStream(stream, _) => {
            insert_in_transaction(engine_state, stream.into_iter(), span, table, signals)
        }
        PipelineData::Value(value @ Value::List { .. }, _) => {
            let span = value.span();
            let vals = value
                .into_list()
                .expect("Value matched as list above, but is not a list");
            insert_in_transaction(engine_state, vals.into_iter(), span, table, signals)
        }
        PipelineData::Value(val, _) => {
            insert_in_transaction(engine_state, std::iter::once(val), span, table, signals)
        }
        _ => Err(ShellError::OnlySupportsThisInputType {
            exp_input_type: "list".into(),
            wrong_type: "".into(),
            dst_span: span,
            src_span: span,
        }),
    }
}

fn insert_in_transaction(
    engine_state: &EngineState,
    stream: impl Iterator<Item = Value>,
    span: Span,
    mut table: Table,
    signals: &Signals,
) -> Result<Value, ShellError> {
    let mut stream = stream.peekable();
    let first_val = match stream.peek() {
        None => return Ok(Value::nothing(span)),
        Some(val) => val.as_record()?.clone(),
    };

    if first_val.is_empty() {
        Err(ShellError::Generic(GenericError::new(
            "Failed to create table",
            "Cannot create table without columns",
            span,
        )))?;
    }

    let table_name = table.name().clone();
    let tx = table.try_init(engine_state, &first_val)?;

    // Preparing a statement takes longer than inserting a row, so keep it while the columns stay the
    // same.
    let mut prepared: Option<(Vec<String>, rusqlite::Statement)> = None;

    for stream_value in stream {
        if let Err(err) = signals.check(&span) {
            drop(prepared);
            tx.rollback().map_err(|e| {
                ShellError::Generic(GenericError::new_internal(
                    "Failed to rollback SQLite transaction",
                    e.to_string(),
                ))
            })?;
            return Err(err);
        }

        let row = stream_value.into_record()?;

        let insert_statement = match &mut prepared {
            Some((columns, statement)) if row.columns().eq(columns.iter()) => statement,
            _ => {
                let columns = row.columns().cloned().collect();
                let statement = prepare_insert(&tx, &table_name, &row)?;
                &mut prepared.insert((columns, statement)).1
            }
        };

        insert_row(engine_state, row, span, insert_statement)?;
    }

    drop(prepared);
    tx.commit().map_err(|e| {
        ShellError::Generic(GenericError::new_internal(
            "Failed to commit SQLite transaction",
            e.to_string(),
        ))
    })?;

    Ok(Value::nothing(span))
}

fn prepare_insert<'conn>(
    conn: &'conn rusqlite::Connection,
    table_name: &str,
    row: &Record,
) -> Result<rusqlite::Statement<'conn>, ShellError> {
    let insert_statement = format!(
        "INSERT INTO {} ({}) VALUES ({})",
        quote_sqlite_identifier(table_name),
        Itertools::intersperse(
            row.columns().map(|c| quote_sqlite_identifier(c)),
            ", ".to_string(),
        )
        .collect::<String>(),
        Itertools::intersperse(itertools::repeat_n("?", row.len()), ", ").collect::<String>(),
    );

    conn.prepare(&insert_statement).map_err(|e| {
        ShellError::Generic(GenericError::new_internal(
            "Failed to prepare SQLite statement",
            e.to_string(),
        ))
    })
}

fn insert_row(
    engine_state: &EngineState,
    row: Record,
    call_span: Span,
    insert_statement: &mut rusqlite::Statement<'_>,
) -> Result<(), ShellError> {
    // map each column value into its SQL representation
    let sql_vals = values_to_sql(engine_state, row.into_iter().map(|(_, val)| val), call_span)?;

    insert_statement
        .execute(rusqlite::params_from_iter(sql_vals))
        .map_err(|e| {
            ShellError::Generic(GenericError::new(
                "Failed to execute SQLite statement",
                e.to_string(),
                call_span,
            ))
        })?;

    Ok(())
}

// Each value stored in an SQLite database (or manipulated by the database engine) has one of the following storage classes:
// NULL. The value is a NULL value.
// INTEGER. The value is a signed integer, stored in 0, 1, 2, 3, 4, 6, or 8 bytes depending on the magnitude of the value.
// REAL. The value is a floating point value, stored as an 8-byte IEEE floating point number.
// TEXT. The value is a text string, stored using the database encoding (UTF-8, UTF-16BE or UTF-16LE).
// BLOB. The value is a blob of data, stored exactly as it was input.
fn nu_value_to_sqlite_type(val: &Value, dst_span: Span) -> Result<&'static str, ShellError> {
    match val.get_type() {
        Type::String => Ok("TEXT"),
        Type::Int => Ok("INTEGER"),
        Type::Float => Ok("REAL"),
        Type::Number => Ok("REAL"),
        Type::Binary => Ok("BLOB"),
        Type::Bool => Ok("BOOLEAN"),
        Type::Date => Ok("DATETIME"),
        Type::Duration => Ok("BIGINT"),
        Type::Filesize => Ok("INTEGER"),
        Type::List(_) | Type::Record(_) | Type::Table(_) => Ok("JSONB"),

        // [NOTE] On null values, we just assume TEXT. This could end up
        // creating a table where the column type is wrong in the table schema.
        // This means the table could end up with the wrong schema.
        Type::Nothing => Ok("TEXT"),

        // intentionally enumerated so that any future types get handled
        Type::Any
        | Type::Block
        | Type::CellPath
        | Type::Closure
        | Type::OneOf(_)
        | Type::Custom(_)
        | Type::Error
        | Type::Range
        | Type::Glob => Err(ShellError::OnlySupportsThisInputType {
            exp_input_type: "sql".into(),
            wrong_type: val.get_type().to_string(),
            dst_span,
            src_span: val.span(),
        }),
    }
}

fn get_columns_with_sqlite_types(
    record: &Record,
    dst_span: Span,
) -> Result<Vec<(String, &'static str)>, ShellError> {
    let mut columns = Vec::with_capacity(record.len());

    for (c, v) in record {
        let sql_type = nu_value_to_sqlite_type(v, dst_span)?;
        columns.push((quote_sqlite_identifier(c), sql_type));
    }

    Ok(columns)
}
