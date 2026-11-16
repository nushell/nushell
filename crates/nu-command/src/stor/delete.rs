use crate::database::{MEMORY_DB, SQLiteDatabase, get_shared_mem_conn};
use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;
use std::fmt::Write;

#[derive(Clone)]
pub struct StorDelete;

impl Command for StorDelete {
    fn name(&self) -> &str {
        "stor delete"
    }

    fn signature(&self) -> Signature {
        Signature::build("stor delete")
            .input_output_types(vec![(Type::Nothing, Type::table())])
            .required_named(
                "table-name",
                SyntaxShape::String,
                "Name of the table you want to delete or delete from.",
                Some('t'),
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
        "Delete a table or specified rows in the in-memory sqlite database."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["sqlite", "remove", "table", "saving", "drop"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Drop a table and check that it is gone.",
                example: "stor create --table-name delete_table --columns {id: int}; stor delete --table-name delete_table; \
                          stor open | query db \"select count(*) as n from sqlite_master where type = 'table' and name = 'delete_table'\" | get n.0",
                result: Some(Value::test_int(0)),
            },
            Example {
                description: "Delete the rows that match a numeric comparison.",
                example: "stor create --table-name delete_number --columns {int1: int}; \
                          [[int1]; [1] [5] [9]] | stor insert --table-name delete_number; \
                          stor delete --table-name delete_number --where-clause 'int1 > 3'; \
                          stor open | query db 'select int1 from delete_number' | get int1",
                result: Some(Value::test_list(vec![Value::test_int(1)])),
            },
            Example {
                description: "Delete the rows that match a string comparison.",
                example: "stor create --table-name delete_string --columns {str1: str}; \
                          [[str1]; [nushell] [other]] | stor insert --table-name delete_string; \
                          stor delete --table-name delete_string --where-clause \"str1 = 'nushell'\"; \
                          stor open | query db 'select str1 from delete_string' | get str1",
                result: Some(Value::test_list(vec![Value::test_string("other")])),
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
        // For dropping/deleting an entire table
        let table_name_opt: Option<String> = call.get_flag(engine_state, stack, "table-name")?;

        // For deleting rows from a table
        let where_clause_opt: Option<String> =
            call.get_flag(engine_state, stack, "where-clause")?;

        if table_name_opt.is_none() && where_clause_opt.is_none() {
            return Err(ShellError::MissingParameter {
                param_name: "requires at least one of table-name or where-clause".into(),
                span,
            });
        }

        if table_name_opt.is_none() && where_clause_opt.is_some() {
            return Err(ShellError::MissingParameter {
                param_name: "using the where-clause requires the use of a table-name".into(),
                span,
            });
        }

        if let Some(new_table_name) = table_name_opt {
            let conn = get_shared_mem_conn()?;
            let sql_stmt = match where_clause_opt {
                None => {
                    // We're deleting an entire table
                    format!("DROP TABLE {new_table_name}")
                }
                Some(where_clause) => {
                    // We're just deleting some rows
                    let mut delete_stmt = format!("DELETE FROM {new_table_name} ");

                    // Yup, this is a bit janky, but I'm not sure a better way to do this without having
                    // --and and --or flags as well as supporting ==, !=, <>, is null, is not null, etc.
                    // and other sql syntax. So, for now, just type a sql where clause as a string.
                    write!(delete_stmt, "WHERE {where_clause}")
                        .expect("writing to a String is infallible");
                    delete_stmt
                }
            };

            // dbg!(&sql_stmt);
            conn.execute(&sql_stmt, []).map_err(|err| {
                ShellError::Generic(GenericError::new_internal(
                    "Failed to delete using the SQLite connection to the in-memory database from delete.rs.",
                    err.to_string(),
                ))
            })?;
        }

        let db = Box::new(SQLiteDatabase::new(
            std::path::Path::new(MEMORY_DB),
            engine_state.signals().clone(),
        ));
        Ok(Value::custom(db, span).into_pipeline_data())
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StorDelete)
    }
}
