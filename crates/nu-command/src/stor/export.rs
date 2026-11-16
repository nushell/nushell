use crate::database::{MEMORY_DB, SQLiteDatabase, get_shared_mem_conn};
use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;

#[derive(Clone)]
pub struct StorExport;

impl Command for StorExport {
    fn name(&self) -> &str {
        "stor export"
    }

    fn signature(&self) -> Signature {
        Signature::build("stor export")
            .input_output_types(vec![(Type::Nothing, Type::table())])
            .required_named(
                "file-name",
                SyntaxShape::String,
                "File name to export the sqlite in-memory database to.",
                Some('f'),
            )
            .allow_variants_without_examples(true)
            .category(Category::Database)
    }

    fn description(&self) -> &str {
        "Export the in-memory sqlite database to a sqlite database file."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["sqlite", "save", "database", "saving", "file"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                // Table names are unique so that examples running in parallel
                // (the in-memory database is shared per process) cannot collide.
                description: "Populate a table, export the database, and check that the file exists.",
                example: "let d = (mktemp -d); let f = ($d | path join nudb.sqlite3); \
                          stor create --table-name export_demo --columns {int1: int}; \
                          stor insert --table-name export_demo --data-record {int1: 1}; \
                          stor export --file-name $f; let ok = ($f | path exists); rm -r $d; $ok",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Export into a subdirectory created beforehand.",
                example: "let d = (mktemp -d); let f = ($d | path join backups/nudb.sqlite3); \
                          mkdir ($f | path dirname); stor create --table-name export_sub --columns {int1: int}; \
                          stor export --file-name $f; let ok = ($f | path exists); rm -r $d; $ok",
                result: Some(Value::test_bool(true)),
            },
            Example {
                description: "Exporting refuses to overwrite an existing file.",
                example: "let d = (mktemp -d); let f = ($d | path join nudb.sqlite3); \
                          stor create --table-name export_twice --columns {id: int}; \
                          stor export --file-name $f; \
                          let refused = (try { stor export --file-name $f; false } catch { true }); \
                          rm -r $d; $refused",
                result: Some(Value::test_bool(true)),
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
        let file_name_opt: Option<String> = call.get_flag(engine_state, stack, "file-name")?;
        let file_name = match file_name_opt {
            Some(file_name) => file_name,
            None => {
                return Err(ShellError::MissingParameter {
                    param_name: "please supply a file name with the --file-name parameter".into(),
                    span,
                });
            }
        };

        let conn = get_shared_mem_conn()?;
        let db = Box::new(SQLiteDatabase::new(
            std::path::Path::new(MEMORY_DB),
            engine_state.signals().clone(),
        ));
        // This uses vacuum. I'm not really sure if this is the best way to do this.
        // I also added backup in the sqlitedatabase impl. If we have problems, we could switch to that.
        db.export_in_memory_database_to_file(&conn, file_name)
            .map_err(|err| {
                ShellError::Generic(GenericError::new_internal(
                    "Failed to open SQLite connection to the in-memory database from export",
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
        nu_test_support::test().examples(StorExport)
    }
}
