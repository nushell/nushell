//! A row of a numbered menu picked by its number, `!2`, on a real terminal
//! (nushell/nushell#19477): that of a menu with a `source`, and that of the completion menu, both
//! with `layout: list`.

use crate::NuCompleter;
use crate::pty_harness::{Then, spawn_pty_test};
use crossterm::event::{KeyCode, KeyModifiers};
use nu_parser::parse;
use nu_protocol::{
    Config, ParsedMenu, Value,
    ast::Expr,
    engine::{Closure, Stack, StateWorkingSet},
    record,
};
use reedline::{DefaultPrompt, Emacs, ReedlineEvent, Signal, default_emacs_keybindings};
use std::sync::Arc;

const CHILD_SCENARIO: &str = "NU_ROW_SELECTOR_PTY_SCENARIO";
const TEST_FILTER: &str =
    "menus::row_selector_pty_tests::a_list_menu_row_is_picked_by_its_number_pty";
const SOURCE: &str = "{|| [alpha bravo charlie delta] | wrap value}";
const PICK: &str = "def pick [fruit: string@[alpha bravo charlie delta]] {}";

#[test]
fn a_list_menu_row_is_picked_by_its_number_pty() {
    if let Ok(scenario) = std::env::var(CHILD_SCENARIO) {
        run_child(&scenario);
        return;
    }
    for (menu, line, rows, selector, taken) in [
        (
            "completion_menu",
            "pick ",
            ["0 alpha", "1 bravo", "2 charlie", "3 delta"],
            "!2",
            "pick charlie ",
        ),
        (
            "fruit_menu",
            "",
            ["0: >ALPHA", "1: bravo", "2: charlie", "3: delta"],
            "!2",
            "charlie",
        ),
    ] {
        let encoded = format!("{menu}:{line}");
        let mut child = spawn_pty_test(TEST_FILTER, CHILD_SCENARIO, &encoded);
        child.wait_for(&format!("> {line}"), Then::Paint);
        child.write_keys(b"\t");
        let shown = child.wait_for(rows[3], Then::Nothing);
        let shown = String::from_utf8_lossy(&shown);
        for row in rows {
            assert!(shown.contains(row), "{row:?} is not in {menu}: {shown}");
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

/// A description menu does not ask for values during the opening probe.
/// Exercise the whole key binding, paint and acceptance path.
#[test]
fn description_menu_shows_and_accepts_examples_pty() {
    let mut child = spawn_pty_test(TEST_FILTER, CHILD_SCENARIO, "examples_menu:ls | sort-by ");
    child.wait_for("> ls | sort-by ", Then::Paint);
    child.write_keys(b"\x1b[1;3B"); // Alt+Down
    child.wait_for("SORT-BY MODIFIED", Then::Paint);
    child.write_keys(b"\r\r");
    child.wait_for(
        "__ROW_SELECTOR_RESULT__ls | sort-by modified\r",
        Then::Nothing,
    );
    child.wait_success();
}

fn run_child(scenario: &str) {
    let (name, line) = scenario.split_once(':').expect("a menu and a line");
    let mut engine_state =
        nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
    let mut working_set = StateWorkingSet::new(&engine_state);
    parse(&mut working_set, None, PICK.as_bytes(), false);
    let block = parse(&mut working_set, None, SOURCE.as_bytes(), false);
    let Expr::Closure(block_id) = block.pipelines[0].elements[0].expr.expr else {
        panic!("{SOURCE} is not a closure");
    };
    assert!(working_set.parse_errors.is_empty());
    let delta = working_set.render();
    engine_state.merge_delta(delta).expect("the source merges");
    let examples = name == "examples_menu";
    let layout = if examples { "description" } else { "list" };
    let menu = ParsedMenu {
        name: Value::test_string(name),
        marker: Value::test_string("| "),
        only_buffer_difference: Some(Value::test_bool(name == "fruit_menu")),
        input_mode: None,
        output_mode: None,
        preselect: None,
        style: Value::test_nothing(),
        r#type: Value::test_record(record! { "layout" => Value::test_string(layout) }),
        source: (name == "fruit_menu").then(|| Closure {
            block_id,
            captures: Vec::new(),
        }),
    };
    let mut config = Config {
        menus: vec![menu],
        ..Config::default()
    };
    // The editor waits for each answer, as `completions.background = false` has it, so the Enter
    // after `!2` takes the row instead of racing the answer for the line `pick !2`.
    config.completions.background = false;
    let config = Arc::new(config);
    let mut keybindings = default_emacs_keybindings();
    let (modifiers, key) = if examples {
        (KeyModifiers::ALT, KeyCode::Down)
    } else {
        (KeyModifiers::NONE, KeyCode::Tab)
    };
    keybindings.add_binding(modifiers, key, ReedlineEvent::Menu(name.into()));
    let editor = reedline::Reedline::create()
        .with_edit_mode(Box::new(Emacs::new(keybindings)))
        .with_ansi_colors(false);
    let mut stack = Stack::new();
    stack.config = Some(Arc::clone(&config));
    let engine_state = Arc::new(engine_state);
    let completer = NuCompleter::new(Arc::clone(&engine_state), Arc::new(stack.clone()));
    let mut editor = crate::reedline_config::add_menus(
        editor.with_completer(Box::new(completer)),
        engine_state,
        &stack,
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
