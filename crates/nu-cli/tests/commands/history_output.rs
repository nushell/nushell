use std::path::Path;

use nu_protocol::{Config, HistoryConfig, HistoryFileFormat};
use nu_test_support::prelude::*;
use nu_test_support::tester::NuTester;
use reedline::{History, HistoryItem, SqliteBackedHistory};

const IMPORT_SINGLE_HISTORY_RECORD: &str = "[[command start_timestamp duration exit_status cwd]; ['echo hi' (date now) 30ms 0 /tmp]] | history import";
const IMPORT_THREE_HISTORY_RECORDS: &str = "[[command start_timestamp duration exit_status cwd]; ['echo one' (date now) 10ms 0 /tmp] ['echo two' (date now) 20ms 0 /tmp] ['echo three' (date now) 30ms 0 /tmp]] | history import";

trait NuTesterHistoryExt {
    /// Keeps history in `history_dir`, in `file_format`.
    fn with_history(self, history_dir: impl AsRef<Path>, file_format: HistoryFileFormat) -> Self;

    fn with_sqlite_history(self, history_dir: impl AsRef<Path>) -> Self
    where
        Self: Sized,
    {
        self.with_history(history_dir, HistoryFileFormat::Sqlite)
    }
}

impl NuTesterHistoryExt for NuTester {
    fn with_history(
        mut self,
        history_dir: impl AsRef<Path>,
        file_format: HistoryFileFormat,
    ) -> Self {
        let history_dir = history_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&history_dir).unwrap();

        self.engine_state.config_dirs.history_dir = history_dir;
        self.engine_state.set_config(Config {
            history: HistoryConfig {
                file_format,
                ..Default::default()
            },
            ..Default::default()
        });
        self.engine_state.generate_nu_constant();
        self
    }
}

/// `history` numbers a plaintext history the way `!n` recalls it: by line,
/// from 1.
#[test]
fn plaintext_history_index_is_the_number_bang_n_recalls(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    let mut tester = test().with_history(&history_dir, HistoryFileFormat::Plaintext);
    std::fs::write(
        history_dir.join("history.txt"),
        "echo one\necho two\necho three\n",
    )
    .unwrap();

    tester.run("history | get index").expect_value_eq([1, 2, 3])
}

#[test]
fn sqlite_history_last_returns_date_for_start_timestamp(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    let mut tester = test().with_sqlite_history(history_dir);
    let () = tester.run(IMPORT_SINGLE_HISTORY_RECORD)?;

    tester
        .run("history | last | get start_timestamp | describe")
        .expect_value_eq("datetime")
}

#[test]
fn sqlite_history_last_returns_duration_for_duration_column(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    let mut tester = test().with_sqlite_history(history_dir);
    let () = tester.run(IMPORT_SINGLE_HISTORY_RECORD)?;

    tester
        .run("history | last | get duration | describe")
        .expect_value_eq("duration")
}

#[test]
fn sqlite_history_select_command_works(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    let mut tester = test().with_sqlite_history(history_dir);
    let () = tester.run(IMPORT_SINGLE_HISTORY_RECORD)?;

    tester
        .run("history | select command | columns | first")
        .expect_value_eq("command")
}

#[test]
fn sqlite_history_select_preserves_pipeline_metadata(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    let mut tester = test().with_sqlite_history(history_dir);
    let () = tester.run(IMPORT_SINGLE_HISTORY_RECORD)?;

    tester
        .run("history | select command cwd | metadata | get path_columns.0")
        .expect_value_eq("cwd")
}

#[test]
fn sqlite_history_select_projection_preserves_order(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    let mut tester = test().with_sqlite_history(history_dir);
    let () = tester.run(IMPORT_THREE_HISTORY_RECORDS)?;

    let command_only: Vec<String> = tester
        .run("history | where command =~ 'echo (one|two|three)' | select command | get command")?;

    let with_timestamp: Vec<String> = tester.run(
            "history | where command =~ 'echo (one|two|three)' | select start_timestamp command | get command",
        )?;

    assert_eq!(command_only, with_timestamp);
    Ok(())
}

fn sqlite_history_path(history_dir: &Path) -> std::path::PathBuf {
    history_dir.join("history.sqlite3")
}

#[test]
fn sqlite_history_clear_removes_all_entries(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    let mut tester = test().with_sqlite_history(&history_dir);
    let () = tester.run(IMPORT_THREE_HISTORY_RECORDS)?;

    let () = tester.run("history --clear")?;

    tester.run("history | length").expect_value_eq(0)
}

#[test]
fn sqlite_history_clear_keeps_database_usable(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    let history_path = sqlite_history_path(&history_dir);
    let mut tester = test().with_sqlite_history(&history_dir);
    let () = tester.run(IMPORT_THREE_HISTORY_RECORDS)?;

    // Stands in for the REPL, which keeps its own connection to the history
    // database open while `history --clear` runs.
    let mut live = SqliteBackedHistory::with_file(history_path.clone(), None, None)
        .expect("open live history connection");

    let () = tester.run("history --clear")?;

    // The live connection must still write to the same database.
    live.save(HistoryItem::from_command_line("echo after clear"))
        .expect("save through live connection");

    // A new session must be able to open the database and add entries.
    let mut fresh = SqliteBackedHistory::with_file(history_path, None, None)
        .expect("reopen history after clear");
    fresh
        .save(HistoryItem::from_command_line("echo fresh session"))
        .expect("save through fresh connection");

    tester
        .run("history | get command")
        .expect_value_eq(["echo after clear", "echo fresh session"])
}

#[test]
fn sqlite_history_excludes_current_history_item(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    let mut tester = test().with_sqlite_history(&history_dir);
    let mut history = SqliteBackedHistory::with_file(sqlite_history_path(&history_dir), None, None)
        .expect("open sqlite history");

    let mut first = HistoryItem::from_command_line("echo one");
    first.duration = Some(std::time::Duration::from_millis(10));
    first.exit_status = Some(0);
    history.save(first).expect("save first");
    // Leave `duration` unset so existing rows with `duration_ms IS NULL` stay visible.
    history
        .save(HistoryItem::from_command_line("echo two"))
        .expect("save second");
    let current = history
        .save(HistoryItem::from_command_line("history | last"))
        .expect("save current");
    let current_id = current.id.expect("saved item id").0;

    tester.engine_state.current_history_item_id = Some(current_id);

    tester
        .run("history | last | get command")
        .expect_value_eq("echo two")?;
    tester
        .run("history --long | last | get command")
        .expect_value_eq("echo two")?;
    tester
        .run("history | select command | last | get command")
        .expect_value_eq("echo two")?;
    tester
        .run("history | first | get command")
        .expect_value_eq("echo one")?;
    tester
        .run("history | skip 1 | get command")
        .expect_value_eq(["echo two"])?;
    tester
        .run("history | select command | uniq | get command")
        .expect_value_eq(["echo one", "echo two"])?;
    tester.run("history | length").expect_value_eq(2)?;
    tester
        .run("history | get command")
        .expect_value_eq(["echo one", "echo two"])?;

    tester.engine_state.current_history_item_id = None;

    tester
        .run("history | last | get command")
        .expect_value_eq("history | last")?;
    tester.run("history | length").expect_value_eq(3)
}

#[test]
fn sqlite_history_excludes_only_item_when_first_command(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    let mut tester = test().with_sqlite_history(&history_dir);
    let mut history = SqliteBackedHistory::with_file(sqlite_history_path(&history_dir), None, None)
        .expect("open sqlite history");
    let current = history
        .save(HistoryItem::from_command_line("history | last"))
        .expect("save current");

    tester.engine_state.current_history_item_id = Some(current.id.expect("saved item id").0);

    tester.run("history | length").expect_value_eq(0)?;
    tester.run("(history | last) == null").expect_value_eq(true)
}
