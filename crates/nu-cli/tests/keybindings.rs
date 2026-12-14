//! A host outside nu-cli builds the keybinding tables `nu`'s line editor uses.

use nu_cli::{KeybindingsMode, create_keybindings};
use nu_protocol::{Config, ParsedKeybinding};
use nu_test_support::prelude::*;
use reedline::{KeyCode, KeyModifiers, ReedlineEvent};

#[test]
fn config_keybindings_change_the_emacs_table() -> Result {
    let mut config = Config::default();
    config.keybindings.push(ParsedKeybinding {
        name: None,
        modifier: Value::test_string("none"),
        keycode: Value::test_string("f5"),
        event: test_record! {
            "send" => "executehostcommand",
            "cmd" => "source $nu.config-path",
        },
        mode: Value::test_string("emacs"),
    });

    let KeybindingsMode::Emacs(keybindings) = create_keybindings(&config)? else {
        panic!("the default edit mode is emacs");
    };

    assert_eq!(
        keybindings.find_binding(KeyModifiers::NONE, KeyCode::F(5)),
        Some(ReedlineEvent::ExecuteHostCommand(
            "source $nu.config-path".into()
        ))
    );
    Ok(())
}
