//! A row of a custom numbered menu picked by its number, `!2`, on a real terminal
//! (nushell/nushell#19477): both `ListMenu` (`layout: "list"`) and `PanelMenu` (`layout: "panel"`,
//! `numbered: true`) number their rows and replace the query and selector on `<Enter>`.

use crate::pty_harness::{Then, spawn_pty_test};
use crossterm::event::{KeyCode, KeyModifiers};
use nu_parser::parse;
use nu_protocol::{
    Config, ParsedMenu, Value,
    ast::Expr,
    engine::{Closure, EngineState, Stack, StateWorkingSet},
    record,
};
use reedline::{DefaultPrompt, Emacs, ReedlineEvent, Signal, default_emacs_keybindings};
use std::sync::Arc;

const CHILD_SCENARIO: &str = "NU_ROW_SELECTOR_PTY_SCENARIO";
const TEST_FILTER: &str =
    "menus::row_selector_pty_tests::a_list_menu_row_is_picked_by_its_number_pty";
const SOURCE: &str = "{|| [alpha bravo charlie delta] | wrap value}";

#[test]
fn a_list_menu_row_is_picked_by_its_number_pty() {
    if let Ok(scenario) = std::env::var(CHILD_SCENARIO) {
        run_child(&scenario);
        return;
    }
    // Exercise both `ListMenu` (`0: >ALPHA` .. `3: delta`) and `PanelMenu` (`0 alpha` .. `3 delta`).
    for (kind, line, wait_last, expected_rows, selector, taken) in [
        (
            "panel",
            "",
            "3 delta",
            ["0 alpha", "1 bravo", "2 charlie"],
            "!2",
            "charlie",
        ),
        (
            "panel",
            "cd ",
            "3 delta",
            ["0 alpha", "1 bravo", "2 charlie"],
            "!0",
            "cd alpha",
        ),
        (
            "list",
            "",
            "3: delta",
            ["0: >ALPHA", "1: bravo", "2: charlie"],
            "!2",
            "charlie",
        ),
    ] {
        let encoded = format!("{kind}:{line}");
        let mut child = spawn_pty_test(TEST_FILTER, CHILD_SCENARIO, &encoded);
        child.wait_for(&format!("> {line}"), Then::Paint);
        child.write_keys(b"\t");
        let shown = child.wait_for(wait_last, Then::Nothing);
        let shown = String::from_utf8_lossy(&shown);
        for row in expected_rows {
            assert!(
                shown.contains(row),
                "{row:?} is not shown in {kind}: {shown}"
            );
        }
        // The painter writes only the cells that change, so each key is waited for on its own.
        for key in selector.chars() {
            child.write_keys(key.to_string().as_bytes());
            child.wait_for(&key.to_string(), Then::Paint);
        }
        child.write_keys(b"\r");
        child.write_keys(b"\r");
        child.wait_for(&format!("__ROW_SELECTOR_RESULT__{taken}\r"), Then::Nothing);
        child.wait_success();
    }
}

fn engine() -> EngineState {
    nu_command::add_shell_command_context(nu_cmd_lang::create_default_context())
}

fn closure(engine_state: &mut EngineState, source: &str) -> Closure {
    let (block_id, delta) = {
        let mut working_set = StateWorkingSet::new(engine_state);
        let block = parse(&mut working_set, None, source.as_bytes(), false);
        assert!(working_set.parse_errors.is_empty(), "{source}");
        let expression = &block.pipelines[0].elements[0].expr;
        let Expr::Closure(block_id) = expression.expr else {
            panic!("{source} is not a closure");
        };
        (block_id, working_set.render())
    };
    engine_state.merge_delta(delta).expect("the closure merges");
    Closure {
        block_id,
        captures: Vec::new(),
    }
}

fn run_child(scenario: &str) {
    let (kind, line) = scenario.split_once(':').unwrap_or(("panel", scenario));
    let mut engine_state = engine();
    let source = closure(&mut engine_state, SOURCE);
    let menu_type = if kind == "list" {
        Value::test_record(record! { "layout" => Value::test_string("list") })
    } else {
        Value::test_record(record! {
            "layout" => Value::test_string("panel"),
            "numbered" => Value::test_bool(true),
        })
    };
    let menu = ParsedMenu {
        name: Value::test_string("fruit_menu"),
        marker: Value::test_string("| "),
        only_buffer_difference: Some(Value::test_bool(true)),
        input_mode: None,
        output_mode: None,
        style: Value::test_nothing(),
        r#type: menu_type,
        source: Some(source),
    };
    let config = Arc::new(Config {
        menus: vec![menu],
        ..Config::default()
    });
    let mut keybindings = default_emacs_keybindings();
    keybindings.add_binding(
        KeyModifiers::NONE,
        KeyCode::Tab,
        ReedlineEvent::Menu("fruit_menu".into()),
    );
    let editor = reedline::Reedline::create()
        .with_edit_mode(Box::new(Emacs::new(keybindings)))
        .with_frame_painter(true)
        .with_ansi_colors(false);
    let mut editor = crate::reedline_config::add_menus(
        editor,
        Arc::new(engine_state),
        &Stack::new(),
        Arc::clone(&config),
        &crate::completions::TerminalTaken::default(),
    )
    .expect("the menu is added");
    editor.run_edit_commands(&[reedline::EditCommand::InsertString(line.to_owned())]);

    let signal = editor
        .read_line(&DefaultPrompt::default())
        .expect("read a line through the terminal");
    let Signal::Success(buffer) = signal else {
        panic!("expected a line, got {signal:?}");
    };
    drop(editor);
    println!("__ROW_SELECTOR_RESULT__{buffer}");
}
