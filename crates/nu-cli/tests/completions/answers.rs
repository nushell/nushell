//! What is made of the answer of an external completer, and what is said when there is no answer.

use super::harness::{World, values};
use nu_cli::CompletionEngine;

/// A world with an external completer that answers with `list`, as a nushell list.
fn world_answering(list: &str) -> World {
    let mut world = World::new(&["Cargo.toml", "crates/", "notes.md"]).expect("a directory");
    world
        .run(&format!(
            "$env.config.completions.external = {{ enable: true, completer: {{|spans| {list}}} }}"
        ))
        .expect("the completer is set");
    world
}

#[test]
fn an_external_that_only_lists_files_is_answered_by_the_files() {
    // As carapace answers `hx`: each value has a trailing space, and the names are the files'.
    let mut world = world_answering(r#"["Cargo.toml " "crates/ " "notes.md "]"#);
    let offered = world.complete_at_end("hx ");
    let mut found = values(&offered);
    found.sort_unstable();
    assert_eq!(found, ["Cargo.toml", "crates/", "notes.md"]);

    // The files are matched as Nushell matches them.
    let mut world = world_answering(r#"["Cargo.toml " "crates/ "]"#);
    assert_eq!(values(&world.complete_at_end("hx ntes")), ["notes.md"]);
}

#[test]
fn an_external_that_lists_more_than_files_is_kept() {
    // The space each ends with is the one that follows it once taken.
    let mut world = world_answering(r#"["Cargo.toml " "--version "]"#);
    let offered = world.complete_at_end("hx ");
    assert_eq!(values(&offered), ["Cargo.toml", "--version"]);
    assert!(offered.iter().all(|candidate| candidate.append_whitespace));

    // Nothing is a path that is not there.
    let mut world = world_answering(r#"["nowhere " "nothing "]"#);
    let offered = world.complete_at_end("hx ");
    assert_eq!(values(&offered), ["nowhere", "nothing"]);
}

#[test]
fn an_empty_answer_says_why_when_the_completer_does() {
    let mut world = World::new(&[]).expect("a directory");
    world
        .run(
            "def reasons [] { { completions: [], message: \"nothing is left to offer\" } }
             def tool [x: string@reasons] {}
             def plain [] { [] }
             def other [x: string@plain] {}",
        )
        .expect("definitions");
    let asked = |line: &str| {
        let engine = CompletionEngine::new(&world.engine, &world.stack);
        let offered = engine.fetch_completions_at(line, line.len());
        (offered.len(), engine.message())
    };
    assert_eq!(asked("tool "), (0, Some("nothing is left to offer".into())));
    assert_eq!(asked("other "), (0, None));
}

#[test]
fn a_completer_that_fails_says_so() {
    let mut world = World::new(&[]).expect("a directory");
    world
        .run(
            "def broken [] { error make { msg: \"no luck\" } }
             def tool [x: string@broken] {}",
        )
        .expect("definitions");
    let engine = CompletionEngine::new(&world.engine, &world.stack);
    assert!(engine.fetch_completions_at("tool ", 5).is_empty());
    assert!(
        engine
            .message()
            .is_some_and(|message| message.contains("no luck"))
    );
}
