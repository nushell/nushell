//! Completion regressions for cursor normalization and command-head replacement.

use super::support::completions_helpers::{new_engine_helper, new_external_engine};
use nu_cli::CompletionEngine;
use nu_protocol::engine::Stack;
use nu_protocol::{SuggestionKind, engine::CommandType};

#[test]
fn file_completion_floors_a_cursor_inside_utf8() {
    let directory = tempfile::tempdir().expect("temporary completion directory");
    std::fs::write(directory.path().join("hello"), "").expect("completion candidate");
    let (_, _, engine_state, stack) = new_engine_helper(
        directory
            .path()
            .to_path_buf()
            .try_into()
            .expect("temporary directory is absolute"),
    );
    let engine = CompletionEngine::new(&engine_state, &stack);
    let source = "ls hé";

    let values = |source: &str, position| {
        engine
            .fetch_completions_within_file("file.nu", position, source)
            .into_iter()
            .map(|item| item.suggestion.value)
            .collect::<Vec<_>>()
    };
    assert!(values(source, 4).contains(&"hello".to_string()));
    assert_eq!(values(source, 5), values(source, 4)); // byte 5 lies inside `é`

    // An oversized cursor clamps to EOF, where a real candidate must still match.
    let source = "ls h";
    assert!(values(source, source.len()).contains(&"hello".to_string()));
    assert_eq!(values(source, usize::MAX), values(source, source.len()));
}

#[test]
fn file_command_completion_preserves_following_arguments() {
    let (_, _, engine_state, stack) = super::support::new_engine();
    let engine = CompletionEngine::new(&engine_state, &stack);
    let source = "fake-cm one";
    let suggestion = engine
        .fetch_completions_within_file("file.nu", 6, source)
        .into_iter()
        .find(|item| item.suggestion.value == "fake-cmd")
        .expect("fake-cmd completion");
    let span = suggestion.suggestion.span;
    assert_eq!((span.start, span.end), (0, 7));
    let mut accepted = source.to_string();
    accepted.replace_range(span.start..span.end, &suggestion.suggestion.value);
    assert_eq!(accepted, "fake-cmd one");

    // The same edit must consume the suffix when no argument follows it.
    let source = "fake-cZZ";
    let suggestion = engine
        .fetch_completions_within_file("file.nu", 6, source)
        .into_iter()
        .find(|item| item.suggestion.value == "fake-cmd")
        .expect("completion in a lone command head");
    assert_eq!(
        (
            suggestion.suggestion.span.start,
            suggestion.suggestion.span.end
        ),
        (0, source.len())
    );

    let source = "fake-cZZ one";
    let suggestion = engine
        .fetch_completions_within_file("file.nu", 6, source)
        .into_iter()
        .find(|item| item.suggestion.value == "fake-cmd")
        .expect("completion matches the typed prefix, not the untyped suffix");
    let span = suggestion.suggestion.span;
    assert_eq!((span.start, span.end), (0, 8));
    let mut accepted = source.to_string();
    accepted.replace_range(span.start..span.end, &suggestion.suggestion.value);
    assert_eq!(accepted, "fake-cmd one");
}

#[test]
fn interactive_multiword_command_still_replaces_the_typed_line() {
    let (_, _, engine_state, stack) = super::support::new_engine();
    let engine = CompletionEngine::new(&engine_state, &stack);
    let source = "config n";
    let suggestion = engine
        .fetch_completions_at(source, source.len())
        .into_iter()
        .find(|item| item.suggestion.value == "config nu")
        .expect("multiword command completion");
    assert_eq!(
        (
            suggestion.suggestion.span.start,
            suggestion.suggestion.span.end
        ),
        (0, source.len())
    );
}

#[test]
fn file_completion_before_a_command_sigil_is_empty() {
    let (_, _, engine_state, stack) = super::support::new_engine();
    let engine = CompletionEngine::new(&engine_state, &stack);
    for (prefix, suffix) in [("", ""), ("print hi; ", ""), ("\n", ""), ("do { ", " }")] {
        for head in ["^", "^ one", "^sle one", "%", "%ls one", "^zzz one"] {
            let source = format!("{prefix}{head}{suffix}");
            assert!(
                engine
                    .fetch_completions_within_file("file.nu", prefix.len(), &source)
                    .is_empty(),
                "unexpected completion before the sigil in {source:?}",
            );
        }
    }
}

#[test]
fn file_completion_after_external_sigil_matches_only_the_typed_prefix() {
    let engine_state = new_external_engine();
    let stack = Stack::new();
    let engine = CompletionEngine::new(&engine_state, &stack);
    let executable = if cfg!(windows) { "sleep.exe" } else { "sleep" };
    for source in ["^slZZ one", "^slZZ"] {
        let suggestions = engine.fetch_completions_within_file("file.nu", 3, source);
        assert_eq!(suggestions.len(), 1, "{source:?}");
        let suggestion = &suggestions[0].suggestion;
        assert_eq!(suggestion.value, executable);
        let span = suggestion.span;
        assert_eq!((span.start, span.end), (1, 5));
        assert!(span.start <= 3 && 3 <= span.end);
        let mut accepted = source.to_string();
        accepted.replace_range(span.start..span.end, &suggestion.value);
        assert_eq!(accepted, source.replace("slZZ", executable));
    }
    assert!(
        engine
            .fetch_completions_within_file("file.nu", 4, "^zzz one")
            .is_empty()
    );
}

#[test]
fn file_completion_after_builtin_sigil_preserves_scope_and_arguments() {
    let (_, _, mut engine_state, mut stack) = super::support::new_engine();
    super::support::merge_input(b"def confiding [] {}", &mut engine_state, &mut stack)
        .expect("custom command sharing the builtin prefix");
    let engine = CompletionEngine::new(&engine_state, &stack);
    let source = "%confiZZ one";
    let suggestions = engine.fetch_completions_within_file("file.nu", 6, source);
    assert!(!suggestions.is_empty());
    assert!(suggestions.iter().all(|item| {
        matches!(
            item.kind,
            Some(SuggestionKind::Command(CommandType::Builtin, _))
        ) && item.suggestion.value.starts_with("confi")
            && item.suggestion.span.start <= 6
            && 6 <= item.suggestion.span.end
    }));
    let suggestion = suggestions
        .iter()
        .find(|item| item.suggestion.value == "config nu")
        .expect("builtin subcommand completion");
    let span = suggestion.suggestion.span;
    assert_eq!((span.start, span.end), (1, 8));
    let mut accepted = source.to_string();
    accepted.replace_range(span.start..span.end, &suggestion.suggestion.value);
    assert_eq!(accepted, "%config nu one");
}

#[test]
fn file_completion_for_wrapped_commands_ignores_the_untyped_suffix() {
    // A wrapped command names a program, so `fake-cmd` has to be on `PATH`.
    let (_root, engine_state, stack) = super::support::new_program_engine(&["fake-cmd"]);
    let engine = CompletionEngine::new(&engine_state, &stack);
    let program = format!("fake-cmd{}", std::env::consts::EXE_SUFFIX);
    for wrapper in ["sudo", "doas"] {
        for tail in ["", " one"] {
            let source = format!("{wrapper} fake-cZZ{tail}");
            let start = wrapper.len() + 1;
            let cursor = start + "fake-c".len();
            let suggestions = engine.fetch_completions_within_file("file.nu", cursor, &source);
            let suggestion = suggestions
                .iter()
                .find(|item| item.suggestion.value == program)
                .unwrap_or_else(|| panic!("missing wrapped command completion for {source:?}"));
            let span = suggestion.suggestion.span;
            assert_eq!((span.start, span.end), (start, start + "fake-cZZ".len()));
            let mut accepted = source.clone();
            accepted.replace_range(span.start..span.end, &suggestion.suggestion.value);
            assert_eq!(accepted, format!("{wrapper} {program}{tail}"));
        }
    }
}

/// Only the last word of a command name is matched fuzzily; the words before it name the
/// command whose subcommands are offered, so `co f` never reaches `config flatten`.
#[test]
fn subcommands_keep_the_words_already_typed() {
    use super::harness::{World, values};

    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run("def co [x?: string] {}; def 'co fix' [] {}; def 'co fetch-all' [] {}")
        .expect("definitions");
    let candidates = world.complete_at_end("co f");
    let offered = values(&candidates);
    assert!(
        offered.contains(&"co fix") && offered.contains(&"co fetch-all"),
        "{offered:?}"
    );
    assert!(
        offered.iter().all(|value| value.starts_with("co ")),
        "{offered:?}"
    );

    let candidates = world.complete_at_end("str rep");
    assert_eq!(values(&candidates).first(), Some(&"str replace"));
}

/// A directory named exactly is the one meant: `crates/cli/src/comp` stays in `crates/cli/src/`,
/// however loosely `comp` matches, and does not reach `crates/cmd-plugin/src/commands/`.
#[test]
fn a_directory_named_exactly_narrows_the_path() {
    use super::harness::{World, values};

    let mut world = World::new(&[
        "crates/cli/src/completer.rs",
        "crates/cli/src/completions/",
        "crates/cmd-plugin/src/commands/",
    ])
    .expect("nested entries");
    let candidates = world.complete_at_end("open crates/cli/src/comp");
    let mut offered = values(&candidates);
    offered.sort_unstable();
    assert_eq!(
        offered,
        ["crates/cli/src/completer.rs", "crates/cli/src/completions/"]
    );
}

/// A completer's value that names a declared subcommand (`checkout` after `git`) is that command:
/// it is offered once, as a command, so it is tagged and previewed with the command's help.
#[test]
fn a_value_naming_a_subcommand_is_that_command() {
    use super::harness::World;

    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run(
            "def subs [] { [checkout cherry] }
             extern tool [command?: string@subs]
             # Switch branches.
             extern 'tool checkout' []",
        )
        .expect("definitions");
    let shown = world
        .eval("debug complete 'tool ch|' | get shown | each {|s| $'($s.value):($s.kind)' }")
        .expect("debug complete runs");
    let mut shown: Vec<String> = shown
        .into_list()
        .expect("a list")
        .into_iter()
        .map(|value| value.coerce_into_string().expect("text"))
        .collect();
    shown.sort();
    assert_eq!(shown, ["checkout:command", "cherry:value"]);
}

/// Files are offered where an argument may be a path: a path, directory or glob type, a
/// `oneof` holding one, an untyped argument, or a command that takes unknown arguments.
/// A `string` or any other type never lists the directory, nor does an argument past the
/// end of the signature.
#[test]
fn files_are_offered_only_where_a_path_may_go() {
    use super::harness::{World, values};

    let mut world = World::new(&["first.txt", "folder/"]).expect("ordinary names");
    world
        .run(
            "def typed [a?: string] {}
             def number [a?: int] {}
             def untyped [a?] {}
             def file [a?: path] {}
             def dir [a?: directory] {}
             def either [a?: oneof<int, path>] {}
             def none [] {}
             def --wrapped wrapper [...rest] {}
             def declines [] { null }
             def declined [a?: string@declines] {}
             def declined_path [a?: path@declines] {}",
        )
        .expect("definitions");
    // Which entries are offered, not their order.
    let offered = |world: &mut World, line: &str| -> Vec<String> {
        let mut found: Vec<String> = values(&world.complete_at_end(line))
            .into_iter()
            .map(str::to_owned)
            .collect();
        found.sort();
        found
    };

    // A completer that declines leaves the argument to its type.
    for line in [
        "typed f",
        "number f",
        "none f",
        "str replace f",
        "declined f",
    ] {
        assert_eq!(offered(&mut world, line), Vec::<String>::new(), "{line}");
    }
    for line in [
        "untyped f",
        "file f",
        "either f",
        "wrapper f",
        "start f",
        "declined_path f",
    ] {
        assert_eq!(
            offered(&mut world, line),
            ["first.txt", "folder/"],
            "{line}"
        );
    }
    assert_eq!(offered(&mut world, "dir f"), ["folder/"]);
}

/// With nothing typed there is nothing to rank by, and a completer's own order means something
/// (recent branches first), so it is kept; a completer that asks for `sort: true` gets the
/// alphabetical order instead. Typing ranks as usual.
#[test]
fn a_completers_order_is_kept_until_something_is_typed() {
    use super::harness::{World, values};

    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run(
            "def ordered [] { [beta alpha gamma] }
             def sorted [] { {options: {sort: true}, completions: [beta alpha gamma]} }
             def keep [a?: string@ordered] {}
             def sort [a?: string@sorted] {}",
        )
        .expect("definitions");
    assert_eq!(
        values(&world.complete_at_end("keep ")),
        ["beta", "alpha", "gamma"]
    );
    assert_eq!(
        values(&world.complete_at_end("sort ")),
        ["alpha", "beta", "gamma"]
    );
    assert_eq!(
        values(&world.complete_at_end("keep a")).first(),
        Some(&"alpha")
    );
}
