use std::path::Path;

use nu_protocol::{Config, HistoryConfig, HistoryFileFormat, shell_error::ErrorSite};
use nu_test_support::prelude::*;
use nu_test_support::tester::NuTester;
use reedline::{
    FileBackedHistory, History, HistoryItem, HistoryItemId, ReedlineError, SearchQuery,
    SqliteBackedHistory,
};
use rstest::rstest;

trait NuTesterHistoryExt {
    fn with_history(self, history_dir: impl AsRef<Path>, format: HistoryFileFormat) -> Self;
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
    history.search(SearchQuery::everything(
        reedline::SearchDirection::Forward,
        None,
    ))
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

    let () = test()
        .with_history(&history_dir, HistoryFileFormat::Sqlite)
        .run("[[cwd command]; [/tmp some_command]] | history import")?;

    let got = query_all(&*open_backend(&history_dir, HistoryFileFormat::Sqlite).unwrap()).unwrap();
    let want_history = vec![HistoryItem {
        id: Some(HistoryItemId::new(1)),
        command_line: "some_command".to_string(),
        cwd: Some("/tmp".to_string()),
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

    let () = test()
        .with_history(&history_dir, HistoryFileFormat::Sqlite)
        .run("history import")?;

    let got = query_all(&*open_backend(&history_dir, HistoryFileFormat::Sqlite).unwrap()).unwrap();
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

    let () = test()
        .with_history(&history_dir, dst_format)
        .run("history import")?;

    let got = query_all(&*open_backend(&history_dir, dst_format).unwrap()).unwrap();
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
            ..EMPTY_ITEM
        },
    ];

    assert_eq!(commands_only(&got), commands_only(&want_history));
    assert_eq!(got, want_history);
    Ok(())
}

#[test]
fn reedline_error_points_at_the_command(playground: Playground) -> Result {
    let history_dir = playground.path().join("nushell");
    std::fs::create_dir_all(&history_dir)?;
    std::fs::write(
        history_dir.join(HistoryFileFormat::Sqlite.default_file_name()),
        b"not a sqlite database",
    )?;

    let mut tester = test().with_history(&history_dir, HistoryFileFormat::Sqlite);
    let err = match tester
        .run("echo bar | history import")
        .expect_shell_error()?
    {
        ShellError::Generic(err) => err,
        other => panic!("expected a generic error, got: {other:?}"),
    };

    let ErrorSite::Span(span) = err.site else {
        panic!("expected a span in the command, got: {:?}", err.site);
    };
    assert_eq!(
        tester.engine_state.get_span_contents(span),
        b"history import"
    );
    Ok(())
}
