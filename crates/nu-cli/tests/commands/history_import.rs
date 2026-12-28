use std::path::Path;

use nu_protocol::{Config, HistoryConfig, HistoryFileFormat};
use nu_test_support::prelude::*;
use nu_test_support::tester::NuTester;
use reedline::{
    FileBackedHistory, History, HistoryItem, HistoryItemId, HistorySessionId, HistoryTimestamp,
    ReedlineError, SearchDirection, SearchQuery, SqliteBackedHistory,
};
use rstest::rstest;

trait NuTesterHistoryExt {
    fn with_history(self, history_dir: impl AsRef<Path>, format: HistoryFileFormat) -> Self;
    fn with_isolated_sqlite_history(
        self,
        history_dir: impl AsRef<Path>,
        session_id: HistorySessionId,
    ) -> Self;
}

impl NuTesterHistoryExt for NuTester {
    fn with_history(mut self, history_dir: impl AsRef<Path>, format: HistoryFileFormat) -> Self {
        let history_dir = history_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&history_dir).unwrap();

        self.engine_state.config_dirs.history_dir = history_dir;
        self.engine_state.set_config(Config {
            history: HistoryConfig {
                file_format: format,
                ..Default::default()
            },
            ..Default::default()
        });
        self.engine_state.generate_nu_constant();
        self
    }

    fn with_isolated_sqlite_history(
        mut self,
        history_dir: impl AsRef<Path>,
        session_id: HistorySessionId,
    ) -> Self {
        let history_dir = history_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&history_dir).unwrap();

        self.engine_state.config_dirs.history_dir = history_dir;
        self.engine_state.history_session_id = session_id.into();
        self.engine_state.set_config(Config {
            history: HistoryConfig {
                file_format: HistoryFileFormat::Sqlite,
                isolation: true,
                ..Default::default()
            },
            ..Default::default()
        });
        self.engine_state.generate_nu_constant();
        self
    }
}

fn open_backend(
    history_dir: &Path,
    format: HistoryFileFormat,
) -> Result<Box<dyn History>, ReedlineError> {
    fn boxed(be: impl History + 'static) -> Box<dyn History> {
        Box::new(be)
    }

    match format {
        HistoryFileFormat::Plaintext => FileBackedHistory::with_file(
            100,
            history_dir.join(HistoryFileFormat::Plaintext.default_file_name()),
        )
        .map(boxed),
        HistoryFileFormat::Sqlite => SqliteBackedHistory::with_file(
            history_dir.join(HistoryFileFormat::Sqlite.default_file_name()),
            None,
            None,
        )
        .map(boxed),
    }
}

fn query_all(history: &dyn History) -> Result<Vec<HistoryItem>, ReedlineError> {
    history.search(SearchQuery::everything(SearchDirection::Forward, None))
}

fn save_all(history: &mut dyn History, items: Vec<HistoryItem>) -> Result<(), ReedlineError> {
    for item in items {
        history.save(item)?;
    }
    Ok(())
}

fn commands_only(items: &[HistoryItem]) -> Vec<&str> {
    items
        .iter()
        .map(|item| item.command_line.as_str())
        .collect()
}

fn assert_timestamp_in_range(
    item: &HistoryItem,
    before: HistoryTimestamp,
    after: HistoryTimestamp,
) {
    let ts = item
        .start_timestamp
        .expect("imported sqlite item should have a start_timestamp");
    assert!(
        ts >= before && ts <= after,
        "expected start_timestamp {ts:?} in [{before:?}, {after:?}]"
    );
}

const EMPTY_ITEM: HistoryItem = HistoryItem {
    command_line: String::new(),
    id: None,
    start_timestamp: None,
    session_id: None,
    hostname: None,
    cwd: None,
    duration: None,
    exit_status: None,
    more_info: None,
};

#[test]
fn history_import_pipe_string(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");

    let () = test()
        .with_history(&history_dir, HistoryFileFormat::Plaintext)
        .run("echo bar | history import")?;

    let got =
        query_all(&*open_backend(&history_dir, HistoryFileFormat::Plaintext).unwrap()).unwrap();
    let want_history = vec![HistoryItem {
        id: Some(HistoryItemId::new(1)),
        command_line: "bar".to_string(),
        ..EMPTY_ITEM
    }];

    assert_eq!(commands_only(&got), commands_only(&want_history));
    assert_eq!(got, want_history);
    Ok(())
}

#[test]
fn history_import_pipe_record(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    let before = HistoryTimestamp::now();

    let () = test()
        .with_history(&history_dir, HistoryFileFormat::Sqlite)
        .run("[[cwd command]; [/tmp some_command]] | history import")?;

    let after = HistoryTimestamp::now();
    let got = query_all(&*open_backend(&history_dir, HistoryFileFormat::Sqlite).unwrap()).unwrap();
    assert_eq!(got.len(), 1);
    assert_timestamp_in_range(&got[0], before, after);
    let want_history = vec![HistoryItem {
        id: Some(HistoryItemId::new(1)),
        command_line: "some_command".to_string(),
        cwd: Some("/tmp".to_string()),
        start_timestamp: got[0].start_timestamp,
        ..EMPTY_ITEM
    }];

    assert_eq!(commands_only(&got), commands_only(&want_history));
    assert_eq!(got, want_history);
    Ok(())
}

#[test]
fn to_empty_plaintext(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    save_all(
        &mut *open_backend(&history_dir, HistoryFileFormat::Sqlite).unwrap(),
        vec![
            HistoryItem {
                command_line: "foo".to_string(),
                ..EMPTY_ITEM
            },
            HistoryItem {
                command_line: "bar".to_string(),
                ..EMPTY_ITEM
            },
        ],
    )
    .unwrap();

    let () = test()
        .with_history(&history_dir, HistoryFileFormat::Plaintext)
        .run("history import")?;

    let got =
        query_all(&*open_backend(&history_dir, HistoryFileFormat::Plaintext).unwrap()).unwrap();
    let want_history = vec![
        HistoryItem {
            id: Some(HistoryItemId::new(1)),
            command_line: "foo".to_string(),
            ..EMPTY_ITEM
        },
        HistoryItem {
            id: Some(HistoryItemId::new(2)),
            command_line: "bar".to_string(),
            ..EMPTY_ITEM
        },
    ];

    assert_eq!(commands_only(&got), commands_only(&want_history));
    assert_eq!(got, want_history);
    Ok(())
}

#[test]
fn to_empty_sqlite(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    save_all(
        &mut *open_backend(&history_dir, HistoryFileFormat::Plaintext).unwrap(),
        vec![
            HistoryItem {
                command_line: "foo".to_string(),
                ..EMPTY_ITEM
            },
            HistoryItem {
                command_line: "bar".to_string(),
                ..EMPTY_ITEM
            },
        ],
    )
    .unwrap();

    let before = HistoryTimestamp::now();
    let () = test()
        .with_history(&history_dir, HistoryFileFormat::Sqlite)
        .run("history import")?;
    let after = HistoryTimestamp::now();

    let got = query_all(&*open_backend(&history_dir, HistoryFileFormat::Sqlite).unwrap()).unwrap();
    assert_eq!(got.len(), 2);
    for item in &got {
        assert_timestamp_in_range(item, before, after);
    }
    let want_history = vec![
        HistoryItem {
            id: Some(HistoryItemId::new(1)),
            command_line: "foo".to_string(),
            start_timestamp: got[0].start_timestamp,
            ..EMPTY_ITEM
        },
        HistoryItem {
            id: Some(HistoryItemId::new(2)),
            command_line: "bar".to_string(),
            start_timestamp: got[1].start_timestamp,
            ..EMPTY_ITEM
        },
    ];

    assert_eq!(commands_only(&got), commands_only(&want_history));
    assert_eq!(got, want_history);
    Ok(())
}

#[rstest]
#[case::plaintext(HistoryFileFormat::Plaintext)]
#[case::sqlite(HistoryFileFormat::Sqlite)]
fn to_existing(#[ignore] playground: Playground, #[case] dst_format: HistoryFileFormat) -> Result {
    let history_dir = playground.path().join("nushell");

    save_all(
        &mut *open_backend(&history_dir, dst_format).unwrap(),
        vec![
            HistoryItem {
                id: Some(HistoryItemId::new(1)),
                command_line: "original-1".to_string(),
                ..EMPTY_ITEM
            },
            HistoryItem {
                id: Some(HistoryItemId::new(2)),
                command_line: "original-2".to_string(),
                ..EMPTY_ITEM
            },
        ],
    )
    .unwrap();

    let src_format = match dst_format {
        HistoryFileFormat::Plaintext => HistoryFileFormat::Sqlite,
        HistoryFileFormat::Sqlite => HistoryFileFormat::Plaintext,
    };
    save_all(
        &mut *open_backend(&history_dir, src_format).unwrap(),
        vec![HistoryItem {
            id: Some(HistoryItemId::new(1)),
            command_line: "new".to_string(),
            ..EMPTY_ITEM
        }],
    )
    .unwrap();

    let before = HistoryTimestamp::now();
    let () = test()
        .with_history(&history_dir, dst_format)
        .run("history import")?;
    let after = HistoryTimestamp::now();

    let got = query_all(&*open_backend(&history_dir, dst_format).unwrap()).unwrap();
    assert_eq!(got.len(), 3);
    let new_timestamp = match dst_format {
        HistoryFileFormat::Sqlite => {
            assert_timestamp_in_range(&got[2], before, after);
            got[2].start_timestamp
        }
        HistoryFileFormat::Plaintext => None,
    };
    // Both formats number from 1: plaintext by line, SQLite as the ids
    // above were saved.
    let want_history = vec![
        HistoryItem {
            id: Some(HistoryItemId::new(1)),
            command_line: "original-1".to_string(),
            ..EMPTY_ITEM
        },
        HistoryItem {
            id: Some(HistoryItemId::new(2)),
            command_line: "original-2".to_string(),
            ..EMPTY_ITEM
        },
        HistoryItem {
            id: Some(HistoryItemId::new(3)),
            command_line: "new".to_string(),
            start_timestamp: new_timestamp,
            ..EMPTY_ITEM
        },
    ];

    assert_eq!(commands_only(&got), commands_only(&want_history));
    assert_eq!(got, want_history);
    Ok(())
}

#[rstest]
#[case::isolation_off_during_import(false)]
#[case::isolation_on_during_import(true)]
fn sqlite_imported_from_plaintext_visible_in_new_isolated_session(
    #[ignore] playground: Playground,
    #[case] isolation_during_import: bool,
) -> Result {
    let history_dir = playground.path().join("nushell");
    save_all(
        &mut *open_backend(&history_dir, HistoryFileFormat::Plaintext).unwrap(),
        vec![
            HistoryItem {
                command_line: "first-cmd".to_string(),
                ..EMPTY_ITEM
            },
            HistoryItem {
                command_line: "second-cmd".to_string(),
                ..EMPTY_ITEM
            },
        ],
    )
    .unwrap();

    let import_session = HistorySessionId::new(100);
    let mut tester = if isolation_during_import {
        test().with_isolated_sqlite_history(&history_dir, import_session)
    } else {
        test().with_history(&history_dir, HistoryFileFormat::Sqlite)
    };
    let () = tester.run("history import")?;
    let after = HistoryTimestamp::now();

    // Open a fresh isolated session strictly after the import completed,
    // matching how a newly started REPL queries SQLite history on Up-arrow.
    let new_session = HistorySessionId::new(200);
    let new_session_start = HistoryTimestamp::from_millis(after.to_millis() + 1);
    let sqlite_path = history_dir.join(HistoryFileFormat::Sqlite.default_file_name());
    let isolated_history =
        SqliteBackedHistory::with_file(sqlite_path, Some(new_session), Some(new_session_start))
            .unwrap();

    let got = isolated_history
        .search(SearchQuery::everything(
            SearchDirection::Backward,
            Some(new_session),
        ))
        .unwrap();
    assert_eq!(commands_only(&got), vec!["second-cmd", "first-cmd"]);
    Ok(())
}

#[test]
fn sqlite_imported_visible_immediately_in_same_isolated_session(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    save_all(
        &mut *open_backend(&history_dir, HistoryFileFormat::Plaintext).unwrap(),
        vec![HistoryItem {
            command_line: "from-file".to_string(),
            ..EMPTY_ITEM
        }],
    )
    .unwrap();

    let active_session = HistorySessionId::new(100);
    let other_session = HistorySessionId::new(200);
    let before = HistoryTimestamp::from_millis(HistoryTimestamp::now().to_millis() - 1);
    let sqlite_path = history_dir.join(HistoryFileFormat::Sqlite.default_file_name());

    // Simulate two isolated sessions started before `history import` runs.
    let active_history =
        SqliteBackedHistory::with_file(sqlite_path.clone(), Some(active_session), Some(before))
            .unwrap();
    let other_history =
        SqliteBackedHistory::with_file(sqlite_path, Some(other_session), Some(before)).unwrap();

    let mut tester = test().with_isolated_sqlite_history(&history_dir, active_session);
    let () = tester.run("history import")?;
    let () = tester.run("'from-pipe' | history import")?;

    let active_got = active_history
        .search(SearchQuery::everything(
            SearchDirection::Backward,
            Some(active_session),
        ))
        .unwrap();
    assert_eq!(commands_only(&active_got), vec!["from-pipe", "from-file"]);

    let other_got = other_history
        .search(SearchQuery::everything(
            SearchDirection::Backward,
            Some(other_session),
        ))
        .unwrap();
    assert!(
        other_got.is_empty(),
        "concurrent isolated session should not see entries imported after it started: {other_got:?}"
    );
    Ok(())
}

#[test]
fn sqlite_import_preserves_explicit_start_timestamp(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");

    let () = test()
        .with_history(&history_dir, HistoryFileFormat::Sqlite)
        .run("[[command start_timestamp]; [historical 2020-01-01T00:00:00Z]] | history import")?;

    let got = query_all(&*open_backend(&history_dir, HistoryFileFormat::Sqlite).unwrap()).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].command_line, "historical");
    assert_eq!(
        got[0].start_timestamp,
        Some(HistoryTimestamp::from_millis(1_577_836_800_000))
    );
    Ok(())
}
