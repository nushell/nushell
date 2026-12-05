//! Completion at sites a keystroke reaches but the fixture tests rarely do: after a comment, on a
//! line continued after a pipe, inside a block or a subexpression, after a redirection, around a
//! wrapper, and with a path whose prefix is not ASCII.
//!
//! Each case is one line and what it must offer, or must not. They run through the same harness as
//! the rest of the suite, so a failure names the line and the candidates.

use super::harness::{Candidate, World, values};

/// Whether `value` is one of the candidates.
fn has(candidates: &[Candidate], value: &str) -> bool {
    values(candidates).contains(&value)
}

#[test]
fn a_comment_is_not_a_completion_site() {
    let mut world = World::new(&["zz-file.txt"]).expect("a world");
    let found = world.complete_at_end("ls # a comment");
    assert!(
        !has(&found, "zz-file.txt"),
        "a comment offered the file: {:?}",
        values(&found)
    );
}

#[test]
fn a_command_resumes_after_a_comment_on_the_next_line() {
    let mut world = World::new(&[]).expect("a world");
    let found = world.complete_at_end("ls # a comment\nop");
    assert!(has(&found, "open"), "{:?}", values(&found));
}

#[test]
fn a_pipe_on_the_next_line_still_completes_the_row_condition() {
    let mut world = World::new(&["zz-file.txt", "zz-dir/"]).expect("a world");
    let found = world.complete_at_end("ls\n| where type == ");
    assert!(has(&found, "file"), "{:?}", values(&found));
    assert!(has(&found, "dir"), "{:?}", values(&found));
}

#[test]
fn a_path_inside_a_def_body_is_completed() {
    let mut world = World::new(&["zz-file.txt"]).expect("a world");
    let found = world.complete_at_end("def f [] { open zz-f");
    assert!(has(&found, "zz-file.txt"), "{:?}", values(&found));
}

#[test]
fn a_statement_after_a_semicolon_inside_a_block_is_completed() {
    let mut world = World::new(&[]).expect("a world");
    let found = world.complete_at_end("do { ls; op");
    assert!(has(&found, "open"), "{:?}", values(&found));
}

#[test]
fn a_let_subexpression_completes_from_the_flow() {
    let mut world = World::new(&["zz-file.txt", "zz-dir/"]).expect("a world");
    let found = world.complete_at_end("let x = (ls | where type == ");
    assert!(has(&found, "file"), "{:?}", values(&found));
    assert!(has(&found, "dir"), "{:?}", values(&found));
}

#[test]
fn a_redirection_target_completes_a_path() {
    let mut world = World::new(&["zz-file.txt"]).expect("a world");
    for line in ["ls out+err> zz-f", "echo hi o+e> zz-f"] {
        let found = world.complete_at_end(line);
        assert!(has(&found, "zz-file.txt"), "{line}: {:?}", values(&found));
    }
}

#[test]
fn a_utf8_prefix_completes_the_file_and_replaces_its_bytes() {
    let mut world = World::new(&["ünï.txt"]).expect("a world");
    let line = "open ünï";
    let found = world.complete_at_end(line);
    let file = found
        .iter()
        .find(|candidate| candidate.value == "ünï.txt")
        .unwrap_or_else(|| panic!("no `ünï.txt` in {:?}", values(&found)));
    assert_eq!(file.span, 5..line.len(), "{file:?}");
}

#[test]
fn a_wrapper_after_an_alias_delegates_its_command_line() {
    let mut world = World::new(&[]).expect("a world");
    world
        .set_path_executables(&["git", "gitk"])
        .expect("a bin directory");
    world
        .run("alias s = sudo -u root")
        .expect("the alias is set");
    let found = world.complete_at_end("s gi");
    assert!(has(&found, "git"), "{:?}", values(&found));
    assert!(has(&found, "gitk"), "{:?}", values(&found));
}

#[test]
fn a_wrapper_option_with_its_value_attached_still_finds_the_command() {
    let mut world = World::new(&[]).expect("a world");
    world
        .set_path_executables(&["git", "gitk"])
        .expect("a bin directory");
    let found = world.complete_at_end("xargs -I{} gi");
    assert!(has(&found, "git"), "{:?}", values(&found));
    assert!(has(&found, "gitk"), "{:?}", values(&found));
}

#[test]
fn a_keyword_block_body_completes_a_path() {
    let mut world = World::new(&["zz-file.txt"]).expect("a world");
    let found = world.complete_at_end("for x in [1] { open zz-f");
    assert!(has(&found, "zz-file.txt"), "{:?}", values(&found));
}

#[test]
fn a_delegate_does_not_receive_the_redirection_after_it() {
    let mut world = World::new(&[]).expect("a world");
    world
        .set_path_executables(&["zz-tool"])
        .expect("a bin directory");
    let line = "sudo zz- > log";
    let cursor = line.find(" > log").expect("the redirection");
    let found = world.complete(line, cursor);
    assert!(has(&found, "zz-tool"), "{:?}", values(&found));
}

#[test]
fn known_sites_answer_something() {
    let mut world = World::new(&["zz-file.txt", "zz-dir/"]).expect("a world");
    for line in ["open ", "cd ", "ls | where "] {
        assert!(
            !world.complete_at_end(line).is_empty(),
            "{line} offered nothing"
        );
    }
}
