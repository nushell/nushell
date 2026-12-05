//! Externs written in the completion language, and the providers they name.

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

/// A provider is handed each value the call gives under its own name, switches as flags, and a
/// value the call leaves out does not keep the others from it.
#[test]
fn providers_see_switches_and_inputs_by_name() {
    let source = r#"
        def tool-files [--staged, source?: string] {
            [$"staged-($staged).source-($source | default none)"]
        }
        extern tool [
            ...files: string@tool-files.value
            --staged(-S)
            --source(-s): string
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
        def tool-words [token: record, place: record, buffer: string] {
            let words = $place.command | str join '.'
            [$"($token.text)-($words)-($buffer | str length)"]
        }
        extern tool [
            ...words: string@tool-words.value
        ]
    "#;
    assert_eq!(offered(source, "tool a b"), ["b-tool.a.b-8"]);
}

/// A provider handed the token narrows its answer itself: what it gives is offered as it is,
/// not matched against what is typed again.
#[test]
fn a_provider_handed_the_token_narrows_its_answer() {
    let source = "
        def tool-fruit [token: record] {
            [apple banana cherry] | where $it =~ $token.text
        }
        extern tool [
            fruit: string@tool-fruit.value
        ]
    ";
    assert_eq!(offered(source, "tool ba"), ["banana"]);
    assert_eq!(offered(source, "tool an"), ["banana"]);
    assert!(offered(source, "tool x").is_empty());
}

/// A call that names its directory (`git -C dir add`) runs its subcommand's providers there.
#[test]
fn providers_run_in_the_directory_the_call_names() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let name = dir.path().file_name().expect("a name").to_string_lossy();
    let source = r#"
        def tool-here [] { [($env.PWD | path basename)] }
        extern tool [
            -C: directory@cwd
        ]
        extern "tool add" [
            ...files: string@tool-here.value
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
        def tool-labels [] { [bug "help wanted"] }
        extern tool [
            --label: list<string@tool-labels.value>
        ]
    "#;
    assert_eq!(
        offered(source, "tool --label bug,he"),
        ["'bug,help wanted'"]
    );
}

/// A provider named alone may answer as a custom completer does.
#[test]
fn a_bare_provider_answers_beside_listed_words() {
    let source = "
        def tool-any [] { [from-provider] }
        extern tool [target?: string@[from-list], --mode: string@tool-any, --[no-]color]
    ";
    assert_eq!(offered(source, "tool "), ["from-list"]);
    assert_eq!(offered(source, "tool --mode "), ["from-provider"]);
}

/// A program an extern declares is meant as written, even when its name is close to a command's.
#[test]
fn a_program_with_an_extern_is_not_corrected() {
    let source = "
        extern lenght [
            target: string@[main]
        ]
    ";
    assert_eq!(offered(source, "lenght m"), ["main"]);
}

/// A provider may answer as a custom completer does, with its completions in a record.
#[test]
fn a_provider_answers_as_a_custom_completer_does() {
    let source = "
        def tool-refs [] { {options: {sort: false}, completions: [main {value: other}]} }
        extern tool [
            target: string@tool-refs.value
        ]
    ";
    assert_eq!(offered(source, "tool "), ["main", "other"]);
}
