//! A host outside nu-cli builds the keybinding tables `nu`'s line editor uses.

use nu_cli::{KeybindingsMode, create_keybindings};
use nu_protocol::{Config, EditBindings, ParsedKeybinding, ShellError, Value, record};
use reedline::{KeyCode, KeyModifiers, ReedlineEvent};

fn emacs_binding(modifier: &str, keycode: &str, event: Value) -> ParsedKeybinding {
    ParsedKeybinding {
        name: None,
        modifier: Value::test_string(modifier),
        keycode: Value::test_string(keycode),
        event,
        mode: Value::test_string("emacs"),
    }
}

#[test]
fn config_keybindings_change_the_emacs_table() -> Result<(), ShellError> {
    let mut config = Config::default();
    config.keybindings.push(emacs_binding(
        "none",
        "f5",
        Value::test_record(record! {
            "send" => Value::test_string("executehostcommand"),
            "cmd" => Value::test_string("source $nu.config-path"),
        }),
    ));
    config
        .keybindings
        .push(emacs_binding("control", "char_a", Value::test_nothing()));

    let KeybindingsMode::Emacs(keybindings) = create_keybindings(&config)? else {
        panic!("the default edit mode is emacs");
    };

    assert_eq!(
        keybindings.find_binding(KeyModifiers::NONE, KeyCode::F(5)),
        Some(ReedlineEvent::ExecuteHostCommand(
            "source $nu.config-path".into()
        ))
    );
    assert_eq!(
        keybindings.find_binding(KeyModifiers::CONTROL, KeyCode::Char('a')),
        None
    );
    Ok(())
}

#[test]
fn vi_edit_mode_builds_the_vi_tables() -> Result<(), ShellError> {
    let config = Config {
        edit_mode: EditBindings::Vi,
        ..Config::default()
    };

    let mode = create_keybindings(&config)?;

    assert!(matches!(mode, KeybindingsMode::Vi { .. }));
    Ok(())
}
