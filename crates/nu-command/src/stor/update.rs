use crate::database::{MEMORY_DB, SQLiteDatabase, get_shared_mem_conn, values_to_sql};
use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;
use rusqlite::{Connection, params_from_iter};
use std::fmt::Write;

#[derive(Clone)]
pub struct StorUpdate;

impl Command for StorUpdate {
    fn name(&self) -> &str {
        "stor update"
    }

    fn signature(&self) -> Signature {
        Signature::build("stor update")
            .input_output_types(vec![
                (Type::Nothing, Type::table()),
                (Type::record(), Type::table()),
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
                "update-record",
                SyntaxShape::record(),
                "A record of column names and column values to update in the specified table. Takes precedence over pipeline input.",
                Some('u'),
            )
            .named(
                "where-clause",
                SyntaxShape::String,
                "A sql string to use as a where clause without the WHERE keyword.",
                Some('w'),
            )
            .allow_variants_without_examples(true)
            .category(Category::Database)
    }

    fn description(&self) -> &str {
        "Update information in a specified table in the in-memory sqlite database."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["sqlite", "storing", "table", "saving", "changing"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Update every row of a table.",
                example: "stor create --table-name update_all --columns {str1: str}; \
                          [[str1]; [a] [b]] | stor insert --table-name update_all; \
                          stor update --table-name update_all --update-record {str1: nushell}; \
                          stor open | query db 'select str1 from update_all' | get str1",
                result: Some(Value::test_list(vec![
                    Value::test_string("nushell"),
                    Value::test_string("nushell"),
                ])),
            },
            Example {
                description: "Update only the rows that match a where clause.",
                example: "stor create --table-name update_where --columns {str1: str, bool1: bool}; \
                          [{str1: a, bool1: true} {str1: b, bool1: false}] | stor insert --table-name update_where; \
                          stor update --table-name update_where --update-record {str1: nushell} --where-clause 'bool1 = 1'; \
                          stor open | query db 'select str1 from update_where' | get str1",
                result: Some(Value::test_list(vec![
                    Value::test_string("nushell"),
                    Value::test_string("b"),
                ])),
            },
            Example {
                description: "Update through pipeline input.",
                example: "stor create --table-name update_pipe --columns {str1: str}; \
                          stor insert --table-name update_pipe --data-record {str1: a}; \
                          {str1: nushell} | stor update --table-name update_pipe; \
                          stor open | query db 'select str1 from update_pipe' | get str1.0",
                result: Some(Value::test_string("nushell")),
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
        let update_record: Option<Record> = call.get_flag(engine_state, stack, "update-record")?;
        let where_clause_opt: Option<Spanned<String>> =
            call.get_flag(engine_state, stack, "where-clause")?;

        let conn = get_shared_mem_conn()?;

        // Check if the record is being passed as input or using the update record parameter
        let columns = handle(span, update_record, input)?;

        process(
            engine_state,
            table_name,
            span,
            &conn,
            columns,
            where_clause_opt,
        )?;

        let db = Box::new(SQLiteDatabase::new(
            std::path::Path::new(MEMORY_DB),
            engine_state.signals().clone(),
        ));
        Ok(Value::custom(db, span).into_pipeline_data())
    }
}

fn handle(
    span: Span,
    update_record: Option<Record>,
    input: PipelineData,
) -> Result<Record, ShellError> {
    // The flag wins over the input: the first statement of a block receives the block's
    // input implicitly, so `each {|r| stor update -t t -u $r }` gets both.
    if let Some(record) = update_record {
        return Ok(record);
    }

    match input {
        PipelineData::Empty => Err(ShellError::MissingParameter {
            param_name: "requires a record".into(),
            span,
        }),
        PipelineData::Value(Value::Record { val, .. }, ..) => Ok(val.into_owned()),
        PipelineData::Value(val, ..) => Err(ShellError::OnlySupportsThisInputType {
            exp_input_type: "record".into(),
            wrong_type: val.get_type().to_string(),
            dst_span: span,
            src_span: val.span(),
        }),
        _ => Err(ShellError::OnlySupportsThisInputType {
            exp_input_type: "record".into(),
            wrong_type: "".into(),
            dst_span: span,
            src_span: span,
        }),
    }
}

fn process(
    engine_state: &EngineState,
    table_name: Option<String>,
    span: Span,
    conn: &Connection,
    record: Record,
    where_clause_opt: Option<Spanned<String>>,
) -> Result<(), ShellError> {
    if table_name.is_none() {
        return Err(ShellError::MissingParameter {
            param_name: "requires at table name".into(),
            span,
        });
    }
    let new_table_name = table_name.unwrap_or("table".into());
    let mut update_stmt = format!("UPDATE {new_table_name} ");

    update_stmt.push_str("SET ");
    let mut placeholders: Vec<String> = Vec::new();

    for (index, (key, _)) in record.iter().enumerate() {
        placeholders.push(format!("{} = ?{}", key, index + 1));
    }
    update_stmt.push_str(&placeholders.join(", "));

    // Yup, this is a bit janky, but I'm not sure a better way to do this without having
    // --and and --or flags as well as supporting ==, !=, <>, is null, is not null, etc.
    // and other sql syntax. So, for now, just type a sql where clause as a string.
    if let Some(where_clause) = where_clause_opt {
        write!(update_stmt, " WHERE {}", where_clause.item)
            .expect("writing to a String is infallible");
    }
    // dbg!(&update_stmt);

    // Get the params from the passed values
    let params = values_to_sql(engine_state, record.values().cloned(), span)?;

    conn.execute(&update_stmt, params_from_iter(params))
        .map_err(|err| {
            ShellError::Generic(GenericError::new_internal(
                "Failed to open SQLite connection to the in-memory database from update",
                err.to_string(),
            ))
        })?;
    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StorUpdate)
    }
}
