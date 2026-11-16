use crate::database::{MEMORY_DB, SQLiteDatabase, get_shared_mem_conn};
use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;

#[derive(Clone)]
pub struct StorReset;

impl Command for StorReset {
    fn name(&self) -> &str {
        "stor reset"
    }

    fn signature(&self) -> Signature {
        Signature::build("stor reset")
            .input_output_types(vec![(Type::Nothing, Type::table())])
            .allow_variants_without_examples(true)
            .category(Category::Database)
    }

    fn description(&self) -> &str {
        "Reset the in-memory database by dropping all tables."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["sqlite", "remove", "table", "saving", "drop"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        // `stor reset` drops every table in the process-wide in-memory database,
        // so asserting a table count here would race with other examples running
        // in parallel. These examples document the command without running it.
        vec![
            Example {
                description: "Drop every table in the in-memory database.",
                example: "stor reset",
                result: None,
            },
            Example {
                description: "Start a fresh session by resetting before creating tables.",
                example: "stor reset; stor create --table-name reset_demo --columns {id: int}",
                result: None,
            },
            Example {
                description: "Resetting an empty database is a no-op.",
                example: "stor reset; stor reset",
                result: None,
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let span = call.head;

        let conn = get_shared_mem_conn()?;
        conn.execute("PRAGMA foreign_keys = OFF", [])
            .map_err(|err| {
                ShellError::Generic(GenericError::new_internal(
                    "Failed to turn off foreign_key protections for reset",
                    err.to_string(),
                ))
            })?;
        let db = Box::new(SQLiteDatabase::new(
            std::path::Path::new(MEMORY_DB),
            engine_state.signals().clone(),
        ));
        // Always restore foreign_keys: this connection is process-global.
        let drop_result = db.drop_all_tables(&conn);
        let restore_result = conn.execute("PRAGMA foreign_keys = ON", []);
        drop_result.map_err(|err| {
            ShellError::Generic(GenericError::new_internal(
                "Failed to drop all tables in memory from reset",
                err.to_string(),
            ))
        })?;
        restore_result.map_err(|err| {
            ShellError::Generic(GenericError::new_internal(
                "Failed to turn on foreign_key protections for reset",
                err.to_string(),
            ))
        })?;

        Ok(Value::custom(db, span).into_pipeline_data())
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StorReset)
    }
}
