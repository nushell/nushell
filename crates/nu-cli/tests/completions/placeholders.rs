//! A `<placeholder>` in a line, as an example leaves it, is completed as the argument it stands
//! for, and replaced whole.

use super::harness::{World, accept, values};

/// A command with two positionals that complete to branches, and a flag that takes one.
const SETUP: &str = "
    def branches [] { [main topic] }
    def refs [] { [v1 v2] }
    extern \"tool\" [first: string@branches, second?: string@refs, --onto(-o): string@refs]
";

#[test]
fn a_placeholder_is_an_empty_token_of_its_argument_and_is_replaced_whole() {
    let mut world = World::new(&[]).expect("a world");
    world.run(SETUP).expect("the setup runs");
    let line = "tool <branch> <from> --onto <ref>";

    // Anywhere in the first one, at its start or its end too, the branches answer.
    for cursor in 5..=13 {
        let found = world.complete(line, cursor);
        assert_eq!(values(&found), ["main", "topic"], "at {cursor}");
        assert!(found.iter().all(|c| c.span == (5..13)), "at {cursor}");
    }
    // The value of a flag is one as well, the last of the line.
    let found = world.complete(line, line.len());
    assert_eq!(values(&found), ["v1", "v2"]);
    assert_eq!(found[0].span, 28..33);

    // Accepting puts the cursor on the end of the placeholder that follows.
    let found = world.complete(line, 8);
    let accepted = accept(line, &found[0]);
    assert_eq!(accepted, "tool main <from> --onto <ref>");
    assert_eq!(found[0].cursor, Some(accepted.find("<from>").unwrap() + 6));
    // Without one that follows, the cursor goes after the value as it does for any word.
    let last = world.complete(line, line.len());
    assert_eq!(last[0].cursor, None);
}

#[test]
fn only_the_exact_shape_is_a_placeholder() {
    let mut world = World::new(&[]).expect("a world");
    world.run(SETUP).expect("the setup runs");
    // Text in a string, a word with a space in it, and one that follows a letter are what they
    // are: what is completed is what is typed up to the cursor, and nothing is replaced past it.
    for (line, cursor) in [
        ("tool \"<branch>\"", 13),
        ("tool \"<branch>\"", 7),
        ("tool <a b>", 9),
        ("tool x<branch>", 14),
    ] {
        for found in world.complete(line, cursor) {
            assert_eq!(found.span.end, cursor, "{line:?} at {cursor}: {found:?}");
        }
    }
}
