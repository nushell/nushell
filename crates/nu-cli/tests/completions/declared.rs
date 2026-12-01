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
