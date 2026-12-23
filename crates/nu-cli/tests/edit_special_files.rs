//! Editing a line must not read the devices and pipes it names (#3822, #11829).

use nu_cli::{NuCompleter, NuHighlighter, NuValidator};
use nu_protocol::engine::{EngineState, Stack};
use nu_test_support::{playground::Playground, prelude::*};
use reedline::{Completer, Highlighter, ValidationResult, Validator};
use std::{
    process::Command,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

type Edit = fn(Arc<EngineState>, &str);

fn highlight(engine_state: Arc<EngineState>, line: &str) {
    let highlighter = NuHighlighter::new(engine_state, Arc::new(Stack::new()));
    let text = highlighter.highlight(line, line.len());
    assert_eq!(text.raw_string(), line);
}

fn validate(engine_state: Arc<EngineState>, line: &str) {
    let result = NuValidator { engine_state }.validate(line);
    assert!(matches!(result, ValidationResult::Complete));
}

fn complete(engine_state: Arc<EngineState>, line: &str) {
    NuCompleter::new(engine_state, Arc::new(Stack::new())).complete(line, line.len());
}

/// Nobody writes to the pipe, so reading it would block forever.
#[test]
fn editing_does_not_read_a_named_pipe(playground: Playground) -> Result {
    playground.file("outer.nu", "source pipe")?;
    playground.file("m.nu", "export def f [] { source pipe }")?;
    let status = Command::new("mkfifo")
        .arg(playground.path().join("pipe"))
        .status()?;
    assert!(status.success());

    let mut engine_state =
        nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
    engine_state.add_env_var(
        "PWD".into(),
        Value::test_string(playground.path().to_string_lossy()),
    );
    let engine_state = Arc::new(engine_state);

    let edits: [(&str, Edit); 3] = [
        ("highlighting", highlight),
        ("validating", validate),
        ("completing", complete),
    ];
    for line in [
        "source pipe",
        "source-env pipe",
        "source outer.nu",
        "run pipe",
        "use m.nu",
        "if false { source pipe }",
    ] {
        for (name, edit) in edits {
            let engine_state = engine_state.clone();
            let (done, finished) = mpsc::channel();
            thread::spawn(move || {
                edit(engine_state, line);
                done.send(()).ok();
            });
            assert!(
                finished.recv_timeout(Duration::from_secs(10)).is_ok(),
                "{name} `{line}` read the pipe, or failed"
            );
        }
    }
    Ok(())
}
