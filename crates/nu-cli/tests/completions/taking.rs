//! What taking a suggestion does to the line: it replaces the whole word at the cursor, a space
//! follows a finished argument, and a command that takes only a closure opens it.

use super::harness::{Candidate, World, accept};

/// The candidate whose display is `display`.
fn shown<'a>(candidates: &'a [Candidate], display: &str) -> &'a Candidate {
    candidates
        .iter()
        .find(|candidate| candidate.display == display)
        .unwrap_or_else(|| panic!("{display} among {candidates:#?}"))
}

#[test]
fn a_suggestion_replaces_the_whole_word_at_the_cursor() {
    let mut world = World::new(&["crates/cli/src/lib.rs", "crates/cmd/"]).expect("a tree");

    // `si⌶ze`: taking `size` makes `size`, not `sizeze`.
    let line = "[[size name]; [1 a]] | where size > 1";
    let cursor = line.find("ze >").expect("the cursor");
    let candidates = world.complete(line, cursor);
    let size = shown(&candidates, "size");
    assert_eq!(&line[size.span.clone()], "size");

    // A directory takes the separator it ends with, and leaves the rest of the path.
    let line = "ls crates/cl/src";
    let candidates = world.complete(line, "ls crates/cl".len());
    let cli = shown(&candidates, "crates/cli/");
    assert_eq!(accept(line, cli), "ls crates/cli/src");
}

#[test]
fn a_space_follows_a_finished_argument_but_not_a_directory_or_a_record() {
    let mut world = World::new(&["notes.txt", "src/"]).expect("a tree");
    world
        .run(
            "def branches [] { [main 'rethink/hints'] }
             def tool [...targets: string@branches] {}",
        )
        .expect("a command with a variadic argument");

    let line = "tool rethink/h";
    let candidates = world.complete_at_end(line);
    assert_eq!(
        accept(line, shown(&candidates, "rethink/hints")),
        "tool rethink/hints "
    );

    let candidates = world.complete_at_end("open no");
    assert!(shown(&candidates, "notes.txt").append_whitespace);
    let candidates = world.complete_at_end("open sr");
    assert!(!shown(&candidates, "src/").append_whitespace);

    let candidates = world.complete_at_end("{a: {b: 1}, c: 2} | get ");
    assert!(
        !shown(&candidates, "a").append_whitespace,
        "a record goes on"
    );
    assert!(shown(&candidates, "c").append_whitespace);
}

#[test]
fn a_completer_says_whether_a_space_follows_and_a_trailing_space_becomes_one() {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run(
            "def words [] {
                 [{value: 'kept', append_whitespace: false} 'plain ' 'user@' 'key=']
             }
             def tool [word: string@words] {}",
        )
        .expect("a completer");
    let candidates = world.complete_at_end("tool ");
    let spaced = |display: &str| shown(&candidates, display).append_whitespace;
    assert!(!spaced("kept"), "as the completer says");
    assert!(spaced("plain"), "its own space taken off and given back");
    assert_eq!(shown(&candidates, "plain").value, "plain");
    assert!(!spaced("user@"));
    assert!(!spaced("key="));
}

#[test]
fn a_command_that_takes_only_a_closure_opens_it() {
    let world = World::new(&[]).expect("an empty directory");
    let mut session = world.session();

    let line = "ls | eac";
    let candidates = session.complete(line, line.len());
    let each = shown(&candidates, "each");
    assert_eq!(each.value, "each {  }");
    // `ls | each { ⌶ }`
    assert_eq!(each.cursor, Some("ls | each { ".len()));

    // A closure whose parameters must be named has them named as the examples do.
    let line = "{a: 1} | items";
    let candidates = session.complete(line, line.len());
    let items = shown(&candidates, "items");
    assert_eq!(items.value, "items {|key, value|  }");

    // A flag that takes a closure opens one too.
    let line = "ls | rename --blo";
    let candidates = session.complete(line, line.len());
    assert_eq!(shown(&candidates, "--block").value, "--block {  }");

    // Nor when the closure is already written, nor for `where`, which takes a condition.
    let line = "ls | eac { $in }";
    let candidates = session.complete(line, "ls | eac".len());
    assert_eq!(shown(&candidates, "each").value, "each");
    let line = "ls | whe";
    let candidates = session.complete(line, line.len());
    assert_eq!(shown(&candidates, "where").value, "where");
}

/// A completer is handed the command as it was typed: a cluster of flags once, and words that
/// are no flag of the command's kept.
#[test]
fn a_completer_is_handed_the_words_as_typed() {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run(
            "def show [place: record] { [($place.command | to nuon)] }
             extern tool [--verbose(-v), --port(-p): int, host: string, ...rest: string@show]",
        )
        .expect("an extern");
    let candidates = world.complete_at_end("tool -vp 22 h ls -la x");
    assert_eq!(
        candidates.first().map(|c| c.value.as_str()),
        Some(r#"[tool, -vp, "22", h, ls, -la, x]"#)
    );
}

/// After a command line handed on whole has begun, a word like a flag is that command's.
#[test]
fn a_flag_after_a_delegated_command_is_the_commands() {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run(
            "def rest [buffer: string] {
                 {delegate: {from: (($buffer | str index-of ' ' --utf-8-bytes) + 1)}}
             }
             extern wrap [--quiet, ...command: string@rest]
             extern prog [--alpha, --quick]",
        )
        .expect("a wrapper");
    // The delegated line's first word is a program, completed as its `extern` declares it.
    let candidates = world.complete_at_end("wrap prog --q");
    let offered: Vec<&str> = candidates.iter().map(|c| c.value.as_str()).collect();
    assert_eq!(
        offered,
        ["--quick"],
        "the wrapper's own `--quiet` is not offered"
    );
}

/// A word that runs a command on into its argument is read with the space it forgot.
#[test]
fn a_forgotten_space_is_offered_back() {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run(
            "def tool [] {}
             def 'tool checkout' [target: string] {}",
        )
        .expect("a command with a subcommand");
    let candidates = world.complete_at_end("echohello");
    assert_eq!(
        candidates.first().map(|c| c.value.as_str()),
        Some("echo hello")
    );
    let candidates = world.complete_at_end("tool checkoutmain");
    assert_eq!(
        candidates.first().map(|c| c.value.as_str()),
        Some("tool checkout main")
    );
}

/// Letters scattered through a name are not offered beside one that reads as meant.
#[test]
fn scattered_letters_give_way_to_a_name_that_reads_as_meant() {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run("def selector [] {}; def swift-package-collection [] {}; def git-commit-msg [] {}")
        .expect("commands");
    let offered: Vec<String> = (world.complete_at_end("selec").into_iter())
        .map(|c| c.value)
        .collect();
    assert!(offered.contains(&"selector".to_owned()), "{offered:?}");
    assert!(
        !offered.contains(&"swift-package-collection".to_owned()),
        "{offered:?}"
    );
    // Initials read as meant.
    let offered: Vec<String> = (world.complete_at_end("gcm").into_iter())
        .map(|c| c.value)
        .collect();
    assert!(
        offered.contains(&"git-commit-msg".to_owned()),
        "{offered:?}"
    );
}

/// A program that is no command at all is offered as the one meant, in its place, from wherever
/// the cursor is on its line.
#[test]
fn a_program_that_is_no_command_is_offered_as_the_one_meant() {
    let mut world = World::new(&["Cargo.toml"]).expect("a tree");
    world
        .set_path_executables(&["cargo"])
        .expect("an executable");
    let line = "crgo build ";
    let candidates = world.complete_at_end(line);
    let meant = candidates.first().expect("the command meant");
    assert_eq!(meant.value, "cargo");
    assert_eq!(meant.span, 0..4);
    assert_eq!(super::harness::accept(line, meant), "cargo build ");
    // It is the answer alone: what the arguments of a line that cannot run complete to is not.
    assert_eq!(candidates.len(), 1, "{candidates:#?}");
}

/// What an operator is still waiting for is not a file, and a value read from data is not
/// corrected: one close to it is another value.
#[test]
fn an_operand_is_the_users_to_write() {
    let mut world = World::new(&["notes.txt"]).expect("a tree");
    assert!(world.complete_at_end("1 > ").is_empty());
    // A column of the rows a closure is run on offers its values, which are no files.
    assert!(
        (world.complete_at_end("ls | each { $in.size > ").iter()).all(|c| c.value != "notes.txt")
    );
    let line = "[[size]; [160b] [164b]] | where size == 160b";
    let offered: Vec<String> = (world.complete_at_end(line).into_iter())
        .map(|c| c.value)
        .collect();
    assert!(!offered.contains(&"164b".to_owned()), "{offered:?}");
}

/// An alias that only renames a command is that command, offered once.
#[test]
fn an_alias_that_renames_a_command_is_offered_as_the_command() {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run(
            "def tool [] {}
             def 'tool build' [] {}
             def 'tool bench' [] {}
             alias 'tool b' = tool build",
        )
        .expect("a command and an alias of a subcommand");
    let offered: Vec<String> = (world.complete_at_end("tool b").into_iter())
        .map(|c| c.value)
        .collect();
    assert_eq!(
        offered.first().map(String::as_str),
        Some("tool build"),
        "{offered:?}"
    );
    assert!(!offered.contains(&"tool b".to_owned()), "{offered:?}");
}

/// What is offered of `line`, in order.
fn offered(world: &mut World, line: &str) -> Vec<String> {
    (world.complete_at_end(line).into_iter())
        .map(|c| c.value)
        .collect()
}

/// What a call has been given is not offered to it again.
#[test]
fn what_a_call_has_been_given_is_not_offered_again() {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run(
            "def names [] { [one two three] }
             def tool [--alpha(-a), --beta, ...rest: string@names] {}",
        )
        .expect("a command");
    let left = offered(&mut world, "tool one ");
    assert_eq!(left, ["two", "three"], "{left:?}");
    let left = offered(&mut world, "tool one three ");
    assert_eq!(left, ["two"], "{left:?}");

    let flags = offered(&mut world, "tool --alpha --");
    assert!(flags.contains(&"--beta".to_owned()), "{flags:?}");
    assert!(!flags.contains(&"--alpha".to_owned()), "{flags:?}");
    let flags = offered(&mut world, "tool -a --");
    assert!(!flags.contains(&"--alpha".to_owned()), "{flags:?}");

    let columns = offered(
        &mut world,
        "[[name type size]; [a b 1]] | select name type ",
    );
    assert_eq!(columns, ["size"], "{columns:?}");
}

const ROWS: &str = "[[size name modified]; [1kb a 2020-01-01]]";

/// A condition goes on with what can come next, however far it is chained.
#[test]
fn a_condition_is_helped_along_however_far_it_is_chained() {
    let mut world = World::new(&[]).expect("an empty directory");
    let mut after = |rest: &str| offered(&mut world, &format!("{ROWS} | where {rest}"));
    assert_eq!(after("size > 1b "), ["and", "or", "xor"]);
    assert_eq!(after("size > 1b a"), ["and"]);
    assert!(after("size > 1b and name ").contains(&"==".to_owned()));
    assert_eq!(
        after("size > 1b and name == "),
        ["a"],
        "the second comparison's value is read from the data too"
    );
    assert_eq!(
        after("size > 1b or size < 2b and "),
        ["size", "name", "modified"]
    );
}

/// A number takes the units the column it is compared with can have, and a date what it is
/// usually compared with.
#[test]
fn a_value_is_completed_as_what_its_column_holds() {
    let mut world = World::new(&[]).expect("an empty directory");
    let mut after = |rest: &str| offered(&mut world, &format!("{ROWS} | where {rest}"));
    assert_eq!(after("size > 1").first().map(String::as_str), Some("1kb"));
    assert_eq!(after("size > 1k"), ["1kb", "1kib"]);
    assert_eq!(
        after("modified > ").first().map(String::as_str),
        Some("(date now) - 1hr")
    );
    assert_eq!(
        after("modified > (date now) - ")
            .first()
            .map(String::as_str),
        Some("1hr")
    );
    assert_eq!(
        after("modified > (date now) - 1d"),
        ["1day"],
        "a span of time has the units of one"
    );
    assert_eq!(
        after("modified older-than ").first().map(String::as_str),
        Some("1hr")
    );
}

/// What another language says of a condition is offered as what nushell says, alone, in its
/// place, from wherever the cursor is after it.
#[test]
fn a_word_from_another_language_is_offered_as_what_nushell_says() {
    let mut world = World::new(&[]).expect("an empty directory");
    for (written, meant) in [
        ("=", "=="),
        ("===", "=="),
        ("=>", ">="),
        ("<>", "!="),
        ("&&", "and"),
        ("||", "or"),
    ] {
        let start = format!("{ROWS} | where size {written}");
        let line = format!("{start} 1b ");
        let candidates = world.complete_at_end(&line);
        assert_eq!(candidates.len(), 1, "{written}: {candidates:#?}");
        let fix = &candidates[0];
        assert_eq!(fix.value, meant);
        assert_eq!(&line[fix.span.clone()], written);
        // Only the operator changes.
        assert_eq!(
            accept(&line, fix),
            format!("{ROWS} | where size {meant} 1b ")
        );
    }
    // On its way to `==` it is offered what it can become, and corrected for nothing yet.
    let line = format!("{ROWS} | where name =");
    let offered: Vec<String> = (world.complete_at_end(&line).into_iter())
        .map(|c| c.value)
        .collect();
    assert!(offered.len() > 1 && offered[0] == "==", "{offered:?}");

    let line = format!("{ROWS} | where size > 1 kb ");
    let fix = &world.complete_at_end(&line)[0];
    assert_eq!(fix.value, "1kb");
    assert_eq!(accept(&line, fix), format!("{ROWS} | where size > 1kb "));
}

/// A record is written from what says what its keys are.
#[test]
fn a_record_is_helped_along_by_what_says_what_its_keys_are() {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run("def tool [settings: record<depth: int, name: string>] {}")
        .expect("a command");
    // The records beside it in a list.
    let line = "[{os: linux, arch: x86}, {";
    assert_eq!(offered(&mut world, line), ["os: ", "arch: "]);
    let line = "[{os: linux, arch: x86}, {os: mac, ";
    assert_eq!(offered(&mut world, line), ["arch: "]);
    let line = "[{os: linux, arch: x86}, {os: mac}, {os: ";
    assert_eq!(offered(&mut world, line), ["linux", "mac"]);
    // The parameter it is for.
    assert_eq!(offered(&mut world, "tool {"), ["depth: ", "name: "]);
    assert_eq!(offered(&mut world, "tool {depth: 1, "), ["name: "]);
    // What is assigned to already holds.
    world
        .run("$env.settings = {depth: 1, name: x}")
        .expect("a record");
    let keys = offered(&mut world, "$env.settings = {");
    assert_eq!(keys, ["depth: ", "name: "], "{keys:?}");
    // The rows flowing in.
    let line = "[[name size]; [a 1]] | merge {";
    assert_eq!(offered(&mut world, line), ["name: ", "size: "]);
    let line = "[[name size]; [a 1]] | each { {name: ";
    assert_eq!(offered(&mut world, line), ["$in.name"]);
    // A key taken leaves the cursor at its value.
    let line = "[{os: linux}, {o";
    let key = world.complete_at_end(line).remove(0);
    assert!(!key.append_whitespace);
    assert_eq!(accept(line, &key), "[{os: linux}, {os: ");
    // A closure is left alone.
    assert!(
        offered(&mut world, "[1] | each {|x| ")
            .iter()
            .all(|v| !v.ends_with(": "))
    );
}

/// A condition written with `$in` is helped along as one written with bare columns is, though
/// the parser reads it as an expression and not as a row condition.
#[test]
fn a_condition_written_with_in_is_helped_along_too() {
    let mut world = World::new(&[]).expect("an empty directory");
    let mut after = |rest: &str| offered(&mut world, &format!("{ROWS} | where {rest}"));
    let operators = after("$in.name ");
    assert!(operators.contains(&"==".to_owned()) && operators.contains(&"=~".to_owned()));
    assert!(
        !operators.contains(&"a.txt".to_owned()),
        "no files: {operators:?}"
    );
    let operators = after("$in.name == a or $in.size ");
    assert!(
        operators.contains(&"<".to_owned()),
        "a size is ordered: {operators:?}"
    );
    assert_eq!(after("$in.name == "), ["a"]);
    assert_eq!(
        after("$in.size > 1").first().map(String::as_str),
        Some("1kb")
    );
    assert_eq!(after("$in.size > 1kb "), ["and", "or", "xor"]);
    assert_eq!(after("$in.size > 1kb and $in.name == "), ["a"]);
    assert_eq!(after("$in.size > 1kb or "), ["size", "name", "modified"]);
}
