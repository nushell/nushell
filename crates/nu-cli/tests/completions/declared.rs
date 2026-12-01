//! Completions declared with `export complete`, and the providers they name.

use super::support::{merge_input, new_engine};
use nu_cli::NuCompleter;
use std::sync::Arc;

/// The values offered for `line` once `source` is loaded.
fn offered(source: &str, line: &str) -> Vec<String> {
    let (_, _, mut engine, mut stack) = new_engine();
    assert!(merge_input(source.as_bytes(), &mut engine, &mut stack).is_ok());
    let mut completer = NuCompleter::new(Arc::new(engine), Arc::new(stack));
    completer
        .complete_blocking(line, line.len())
        .iter()
        .map(|suggestion| suggestion.value.clone())
        .collect()
}

/// A provider is handed each input the call gives under its own name, switches as flags, and an
/// input the call leaves out does not keep the others from it.
#[test]
fn providers_see_switches_and_inputs_by_name() {
    let source = r#"
        @non-destructive
        def "tool files" [--staged, source?: string] {
            [$"staged-($staged).source-($source | default none)"]
        }
        export complete [tool] [
            ...files: by "tool files" [staged: --staged, source: --source]
            --staged(-S)
            --source(-s): text
        ]
    "#;
    assert_eq!(offered(source, "tool "), ["staged-false.source-none"]);
    assert_eq!(
        offered(source, "tool --staged "),
        ["staged-true.source-none"]
    );
    assert_eq!(
        offered(source, "tool -s HEAD "),
        ["staged-false.source-HEAD"]
    );
}

/// A provider that declares `token`, `place` or `buffer` is handed what is typed and the call it
/// is typed in, as a custom completer is, so it can match as it likes and read earlier words.
#[test]
fn providers_are_handed_the_token_and_the_line() {
    let source = r#"
        @non-destructive
        def "tool words" [token: record, place: record, buffer: string] {
            let words = $place.command | str join '.'
            [$"($token.text)-($words)-($buffer | str length)"]
        }
        export complete [tool] [
            ...words: by "tool words"
        ]
    "#;
    assert_eq!(offered(source, "tool a b"), ["b-tool.a.b-8"]);
}

/// A provider handed the token narrows its answer itself, here by substring.
#[test]
fn a_provider_handed_the_token_matches_as_it_likes() {
    let source = r#"
        @non-destructive
        def "tool fruit" [token: record] {
            [apple banana cherry] | where $it =~ $token.text
        }
        export complete [tool] [
            fruit: by "tool fruit"
        ]
    "#;
    assert_eq!(offered(source, "tool an"), ["banana"]);
}

/// A call that names its directory (`git -C dir add`) runs its subcommand's providers there.
#[test]
fn providers_run_in_the_directory_the_call_names() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let name = dir.path().file_name().expect("a name").to_string_lossy();
    let source = r#"
        @non-destructive
        def "tool here" [] { [($env.PWD | path basename)] }
        export complete [tool] [
            -C: dir cwd
        ]
        export complete [tool add] [
            ...files: by "tool here"
        ]
    "#;
    let line = format!("tool -C {} add ", dir.path().display());
    assert_eq!(offered(source, &line), [name.into_owned()]);
}

/// An item of a comma list that a bare word cannot hold, `help wanted` after `bug,`, requotes
/// the whole word with it in place.
#[test]
fn a_list_item_with_a_space_requotes_the_word() {
    let source = r#"
        export syntax tool.list over chars {
          root = item ("," item)*
          item = name: until ","
        }
        @non-destructive
        def "tool labels" [] { [bug "help wanted"] }
        export complete [tool] [
            --label: by "tool labels" within tool.list at item.name
        ]
    "#;
    assert_eq!(
        offered(source, "tool --label bug,he"),
        ["'bug,help wanted'"]
    );
}

/// An extern with a completer of its own is answered by the spec that covers it, and its
/// completer answers only what the spec leaves.
#[test]
fn an_extern_completer_falls_back_beside_the_spec() {
    let source = r#"
        def "tool any" [] { [from-extern] }
        export extern tool [target?: string@"tool any", --mode: string@"tool any"]
        export complete [tool] [
            target: words [from-spec]
        ]
    "#;
    assert_eq!(offered(source, "tool "), ["from-spec"]);
    assert_eq!(offered(source, "tool --mode "), ["from-extern"]);
}

/// A program a spec covers is meant as written, even when its name is close to a command's.
#[test]
fn a_program_with_a_spec_is_not_corrected() {
    let source = "
        export complete [lenght] [
            target: words [main]
        ]
    ";
    assert_eq!(offered(source, "lenght m"), ["main"]);
}

/// A provider may answer as a custom completer does, with its completions in a record.
#[test]
fn a_provider_answers_as_a_custom_completer_does() {
    let source = r#"
        @non-destructive
        def "tool refs" [] { {options: {sort: false}, completions: [main {value: other}]} }
        export complete [tool] [
            target: by "tool refs"
        ]
    "#;
    assert_eq!(offered(source, "tool "), ["main", "other"]);
}

/// A dashed word where a provider handed the token is next is answered by it too: it may know
/// options the spec doesn't, as the flags of the command an alias stands for.
#[test]
fn a_provider_handed_the_token_answers_a_dashed_word() {
    let source = r#"
        @non-destructive
        def "tool args" [token: record] {
            [--ours --theirs] | where $it starts-with $token.text
        }
        export complete [tool] [
            alias?: words [co]
            --verbose
            ...args: by "tool args"
        ]
    "#;
    assert_eq!(offered(source, "tool co --ou"), ["--ours"]);
    assert_eq!(offered(source, "tool --ve"), ["--verbose"]);
}
