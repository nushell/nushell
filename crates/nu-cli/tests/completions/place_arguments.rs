//! `place.arguments`: what a completer is told about the rest of the call it completes in.

use super::harness::{World, values};

/// A command whose every parameter is completed by `show`, which answers with the `arguments` it
/// was given as nuon (and is not filtered against what is typed).
const SETUP: &str = "
    def show [place: record] {
        {options: {filter: false}, completions: [($place.arguments | to nuon)]}
    }
    def tool [
        first: string@show
        second?: string@show
        ...rest: string@show
        --long(-l): string@show
        -s: string@show
        --all(-a)
    ] {}
";

/// The `arguments` a completer sees at the end of `line`.
fn arguments_at_end(world: &mut World, line: &str) -> String {
    let candidates = world.complete_at_end(line);
    let [value] = values(&candidates)[..] else {
        panic!("`{line}` should give the one answer of `show`: {candidates:?}");
    };
    value.to_owned()
}

#[test]
fn a_completer_is_told_the_other_arguments_of_its_call() {
    let mut world = World::new(&[]).expect("a world");
    world.run(SETUP).expect("the setup runs");
    let mut at = |line: &str| arguments_at_end(&mut world, line);

    // Positionals by parameter name, the rest as a list, flags by long name, a short-only flag
    // by its short name, and a switch as `true`; in the order written, the rest last.
    assert_eq!(
        at("tool one two three four --long v -s 1 --all "),
        r#"{first: one, second: two, long: v, s: "1", all: true, rest: [three, four]}"#
    );
    // A short spelling of a flag that has a long one still maps by the long name.
    assert_eq!(
        at("tool one -l v -a two "),
        "{first: one, long: v, all: true, second: two}"
    );
    // The argument under the cursor is not among them, whichever kind it is.
    assert_eq!(at("tool one tw"), "{first: one}");
    assert_eq!(at("tool one two thr"), "{first: one, second: two}");
    assert_eq!(at("tool one --long "), "{first: one}");
    assert_eq!(at("tool one -s "), "{first: one}");
    assert_eq!(at("tool one --long va"), "{first: one}");
    assert_eq!(at("tool "), "{}");
    // A value that is not a constant is its source text.
    assert_eq!(
        at("tool one (ls | length) "),
        r#"{first: one, second: "(ls | length)"}"#
    );
}
