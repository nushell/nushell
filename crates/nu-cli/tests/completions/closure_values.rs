//! The values of a column are offered wherever the rows of the pipeline that makes them flow: in
//! the closures and blocks that are run on them, however deep, and through the keywords and
//! commands that only pass them on (`try`, `do`, `if`, `match`, `for`, `let`).
//!
//! Run them with `cargo test -p nu-cli --test tests -- completions::closure_values`.

use super::harness::{World, check_spans};

/// Two files and a directory, so that the `type` column holds `file` twice and `dir` once.
fn world() -> World {
    World::new(&["alpha.txt", "beta.md", "gamma/"]).expect("ordinary names")
}

/// The values offered at the end of `line`, in order.
fn offered(world: &mut World, line: &str) -> Vec<String> {
    (world.complete_at_end(line).into_iter())
        .map(|found| found.value)
        .collect()
}

/// What `ls` holds in the `type` column of [`world`], the commonest value first.
const TYPES: [&str; 2] = ["file", "dir"];

/// What `ls` holds in the `name` column, in order.
const NAMES: [&str; 3] = ["alpha.txt", "beta.md", "gamma"];

/// What the column `type` holds for rows that are directories only.
const DIRECTORY_NAMES: [&str; 1] = ["gamma"];

#[test]
fn a_closure_run_per_row_offers_the_values_of_its_rows() {
    let mut world = world();
    for line in [
        // The row is the first parameter, however it is named and written.
        "ls | where {|r| $r.type == ",
        "ls | where {|r| $r.type != ",
        "ls | where { |row| $row.type == ",
        "ls | where {|r| $r.size > 0b and $r.type == ",
        "ls | where {|r| not ($r.size > 0b) or $r.type == ",
        "ls | each {|f| $f.type == ",
        "ls | each { |x| $x.type == ",
        "ls | each {|f| if $f.type == ",
        "ls | each {|f| if $f.size > 0b and $f.type == ",
        "ls | par-each {|f| $f.type == ",
        "ls | reduce {|it, acc| $it.type == ",
        "ls | all {|f| $f.type == ",
        "ls | any {|f| $f.type == ",
        "ls | group-by {|f| $f.type == ",
        "ls | chunk-by {|f| $f.type == ",
        "ls | skip while {|f| $f.type == ",
        "ls | take while {|f| $f.type == ",
        "ls | update name {|f| $f.type == ",
        "ls | insert extra {|f| $f.type == ",
        "ls | upsert extra {|f| $f.type == ",
        // `$in` is the row too.
        "ls | each { $in.type == ",
        "ls | par-each { $in.type == ",
    ] {
        let found = offered(&mut world, line);
        assert_eq!(found, TYPES, "{line:?}");
    }
    // What is typed narrows them, in a quote too.
    for line in [
        "ls | each {|f| $f.type == d",
        "ls | each {|f| $f.type == 'd",
        "ls | each {|f| $f.type == \"d",
        "ls | where {|f| $f.type == d",
    ] {
        assert_eq!(offered(&mut world, line), ["dir"], "{line:?}");
    }
}

#[test]
fn a_closure_parameter_is_the_element_when_the_elements_are_not_rows() {
    let mut world = world();
    for line in [
        "ls | get name | each {|n| $n == ",
        "ls | get name | each { $in == ",
        "ls | get name | par-each {|n| $n == ",
        "ls | get name | where {|n| $n == ",
        "ls | get name | where $it == ",
        "ls | get name | each {|n| $n =~ ",
        "ls | get name | each {|n| if $n == ",
        "ls | get name | skip while {|n| $n == ",
    ] {
        assert_eq!(offered(&mut world, line), NAMES, "{line:?}");
    }
    // The elements of what the pipeline before was reshaped into.
    assert_eq!(
        offered(
            &mut world,
            "ls | where type == dir | get name | each {|n| $n == "
        ),
        DIRECTORY_NAMES
    );
    // Only the numbers offer to be ordered by, and the sizes of the files are numbers.
    let sizes = offered(&mut world, "ls | get size | each {|s| $s > ");
    assert!(!sizes.is_empty() && sizes.iter().all(|size| size.ends_with('b')));
}

#[test]
fn what_a_closure_is_run_on_is_what_the_pipeline_before_it_made() {
    let mut world = world();
    // The rows that were kept, not every row.
    for line in [
        "ls | where type == dir | each {|d| $d.name == ",
        "ls | where type == dir | where {|d| $d.name == ",
        "ls | where type == dir | sort-by name | each {|d| $d.name == ",
        "ls | where type == dir | first 1 | each {|d| $d.name == ",
        "ls | where type == dir | select name | each {|d| $d.name == ",
        "ls | where type == dir | each {|d| $d.name == ",
        "ls | sort-by type | where type == dir | each {|d| $d.name == ",
    ] {
        assert_eq!(offered(&mut world, line), DIRECTORY_NAMES, "{line:?}");
    }
    // A closure inside a closure is run on its own rows.
    assert_eq!(
        offered(&mut world, "ls | each {|a| ls | where type == "),
        TYPES
    );
    assert_eq!(
        offered(&mut world, "ls | each {|a| ls | each {|b| $b.type == "),
        TYPES
    );
    // The outer row is still the outer one, whatever is around it.
    assert_eq!(
        offered(
            &mut world,
            "ls | where type == dir | each {|a| ls | each {|b| $a.name == "
        ),
        DIRECTORY_NAMES
    );
    assert_eq!(
        offered(
            &mut world,
            "ls | each {|a| ls | where type == dir | each {|b| $b.name == "
        ),
        DIRECTORY_NAMES
    );
}

#[test]
fn the_rows_flow_through_what_only_runs_a_block() {
    let mut world = world();
    for line in [
        "try { ls | where type == ",
        "try { ls | each {|f| $f.type == ",
        "try { ls } catch { ls | where type == ",
        "try { ls | where type == dir } catch { ls | where type == ",
        "do { ls | where type == ",
        "do { ls | each {|f| $f.type == ",
        "do { try { ls | where type == ",
        "if true { ls | where type == ",
        "if (ls | length) > 1 { ls | where type == ",
        "if true { 1 } else { ls | where type == ",
        "if true { 1 } else if false { ls | where type == ",
        "match 1 { 1 => { ls | where type == ",
        "match 1 { _ => (ls | where type == ",
        "for x in [1] { ls | where type == ",
        "while true { ls | where type == ",
        "loop { ls | where type == ",
        "def f [] { ls | where type == ",
        "(ls | where type == ",
        "$\"abc (ls | where type == ",
        "[(ls | where type == ",
        "{a: (ls | where type == ",
        "echo (ls | where type == ",
        // What flows into the block is what flows into the call that runs it.
        "ls | try { $in | where type == ",
        "ls | do { $in | where type == ",
        "ls | do { $in | each {|f| $f.type == ",
        "ls | try { each {|f| $f.type == ",
        "ls | do { where type == ",
        "ls | if true { $in | where type == ",
    ] {
        assert_eq!(offered(&mut world, line), TYPES, "{line:?}");
    }
}

#[test]
fn a_keyword_that_binds_a_row_offers_the_values_of_its_rows() {
    let mut world = world();
    for line in [
        "for x in (ls) { $x.type == ",
        "for x in (ls) { if $x.type == ",
        "for x in (ls | where size > 0b) { $x.type == ",
        "for x in (ls | sort-by name) { $x.type == ",
        "for row in (ls) { ls | where type == ",
        "match (ls | first) { _ if (ls | length) > 0 => 1, _ => 2 }; ls | where type == ",
    ] {
        assert_eq!(offered(&mut world, line), TYPES, "{line:?}");
    }
    assert_eq!(
        offered(
            &mut world,
            "for x in (ls | where type == dir) { $x.name == "
        ),
        DIRECTORY_NAMES
    );
    // The arms of a `match` on a column offer the values of the column as patterns, and a guard
    // compares as any condition does.
    for line in [
        "ls | each {|f| match $f.type { ",
        "ls | each {|f| match $f.type { 'dir' => 1, ",
        "ls | each {|f|\n  match $f.type {\n    'dir' => 1\n    ",
    ] {
        assert_eq!(offered(&mut world, line), TYPES, "{line:?}");
    }
    assert_eq!(
        offered(&mut world, "ls | each {|f| match $f.type { d"),
        ["dir"]
    );
    for line in [
        "ls | each {|f| match $f.type { 'dir' => 1, _ if $f.type == ",
        "ls | each {|f| match 1 { _ if $f.type == ",
        "ls | each {|f| match $f.type { 'dir' => ($f.type == ",
    ] {
        assert_eq!(offered(&mut world, line), TYPES, "{line:?}");
    }
    // Not where a result is written.
    assert!(offered(&mut world, "ls | each {|f| match $f.type { 'dir' => ").is_empty());
}

/// The columns the rows have, in the order `ls` lists them.
const COLUMNS: [&str; 4] = ["name", "type", "size", "modified"];

#[test]
fn the_row_of_a_closure_names_its_columns_wherever_it_is() {
    let mut world = world();
    for line in [
        "ls | do { each {|f| $f.",
        "ls | try { each {|f| $f.",
        "ls | each {|f| match $f.",
        "ls | each {|a| ls | each {|b| $a.",
        "ls | each {|a| ls | each {|b| $b.",
        "for x in (ls) { $x.",
        "for x in (ls) { if $x.",
        "let rows = (ls); $rows | each {|r| $r.",
        "let rows = (ls); for r in $rows { $r.",
        "ls | try { $in.",
        "ls | try { $in | where ",
        "ls | do { where ",
        "ls | do { sort-by ",
    ] {
        assert_eq!(offered(&mut world, line), COLUMNS, "{line:?}");
    }
    assert_eq!(offered(&mut world, "ls | try { each {|f| $f.n"), ["name"]);
}

#[test]
fn a_variable_holding_rows_is_read() {
    let mut world = world();
    for line in [
        "let rows = (ls); $rows | where type == ",
        "let rows = ls; $rows | where type == ",
        "let rows = (ls)\n$rows | where type == ",
        "let rows = (ls); $rows | each {|r| $r.type == ",
        "let rows = (ls); for r in $rows { $r.type == ",
        "const rows = [[type]; [file] [dir] [file]]; $rows | where type == ",
        "let a = (ls); let b = ($a | where size > 0b); $b | where type == ",
        "let a = 1; let rows = (ls); $rows | where type == ",
        "let rows = (ls); do { $rows | where type == ",
        "let rows = (ls); ls | each {|a| $rows | where type == ",
        "let rows = (ls); ls | each {|a| $rows | each {|b| $b.type == ",
        "let rows: table = (ls); $rows | where type == ",
    ] {
        assert_eq!(offered(&mut world, line), TYPES, "{line:?}");
    }
    assert_eq!(
        offered(
            &mut world,
            "let a = (ls); let b = ($a | where type == dir); $b | where name == "
        ),
        DIRECTORY_NAMES
    );
    // A variable of the session is read as it is.
    world
        .run("let kept = (ls | where type == dir)")
        .expect("a variable");
    assert_eq!(
        offered(&mut world, "$kept | where name == "),
        DIRECTORY_NAMES
    );
    assert_eq!(
        offered(&mut world, "$kept | each {|k| $k.name == "),
        DIRECTORY_NAMES
    );
    // A statement that may write is not run to find out what a variable holds.
    for line in [
        "let rows = (rm alpha.txt; ls); $rows | where type == ",
        "let rows = (ls | save out.txt); $rows | where type == ",
        "let rows = (^ls | lines | wrap type); $rows | where type == ",
    ] {
        assert!(offered(&mut world, line).is_empty(), "{line:?}");
    }
    assert!(world.cwd().join("alpha.txt").exists());
    assert!(!world.cwd().join("out.txt").exists());
}

#[test]
fn a_custom_command_that_promises_it_is_non_destructive_is_a_source() {
    let mut world = world();
    world
        .run(
            "@non-destructive
             def people [] {
               ['ann' 'bob' 'ann'] | each {|n| {name: $n, kind: 'person'}}
             }
             def people-unsure [] {
               ['ann' 'bob' 'ann'] | each {|n| {name: $n, kind: 'person'}}
             }
             @non-destructive
             def --env people-home [] {
               ['ann'] | each {|n| {name: $n}}
             }
             @non-destructive
             def sees [...names: string] { $names | each {|n| {name: $n}} }
             alias people-too = people",
        )
        .expect("definitions");
    for line in [
        "people | where name == ",
        "people | where {|p| $p.name == ",
        "people | each {|p| $p.name == ",
        "people | each { $in.name == ",
        "people | sort-by name | where name == ",
        "people | where kind == 'person' | where name == ",
        "people-too | where name == ",
        "let rows = (people); $rows | where name == ",
        "try { people | where name == ",
    ] {
        assert_eq!(offered(&mut world, line), ["ann", "bob"], "{line:?}");
    }
    assert_eq!(offered(&mut world, "people | where kind == "), ["person"]);
    // Without the promise a body that runs a closure is not run, and the promise does not excuse
    // a command that changes the environment.
    for line in [
        "people-unsure | where name == ",
        "people-home | where name == ",
    ] {
        assert!(offered(&mut world, line).is_empty(), "{line:?}");
    }
}

#[test]
fn what_is_read_is_still_bounded_and_does_not_write() {
    let mut world = world();
    // The values are the first rows' and a bounded number of them.
    let found = offered(&mut world, "1..5000 | each {|i| {n: $i}} | where n == ");
    assert!(found.is_empty());
    let found = offered(&mut world, "(1..5000 | wrap n) | where n == ");
    assert!(found.len() <= 50, "{} values", found.len());
    let found = offered(&mut world, "1..5000 | wrap n | each {|r| $r.n == ");
    assert!(found.len() <= 50, "{} values", found.len());
    // Lines that would write are never run to complete them.
    for line in [
        "ls | each {|f| rm $f.name; $f.type == ",
        "touch made.txt; ls | each {|f| $f.type == ",
        "ls | save made.txt; ls | each {|f| $f.type == ",
        "mkdir made; ls | where {|f| $f.type == ",
        "ls | each {|f| (mkdir made) == ",
    ] {
        offered(&mut world, line);
    }
    for made in ["made.txt", "made"] {
        assert!(!world.cwd().join(made).exists(), "{made} was made");
    }
}

/// Every shape above, cut at every place the cursor can be, is answered with spans that hold the
/// cursor, and does not panic.
#[test]
fn every_shape_is_answered_wherever_the_cursor_is() {
    let mut world = world();
    for line in [
        "ls | each {|f| $f.type == dir and $f.name == 'a' }",
        "ls | where {|r| $r.size > 1kb } | each { $in.name == 'b' }",
        "try { ls | where type == dir } catch {|e| $e.msg == 'x' }",
        "for x in (ls) { if $x.type == dir { $x.name } else { null } }",
        "let rows = (ls); $rows | each {|r| match $r.type { 'dir' => 1, _ if $r.name == 'x' => 2, _ => 3 } }",
        "ls | do { $in | where type == dir | each {|d| $d.name =~ 'a' } }",
        "$\"abc (ls | where type == dir | get name | where $it == 'g') def\"",
        "(ls | get name | where ($it | str length) == 5)",
        "ls | each {|a| ls | each {|b| [$a.name $b.name] | where $it == 'x' } }",
        "ls | get name | each {|n| {name: $n, size: ($n | str length)} } | where size > 3",
    ] {
        for cursor in 0..=line.len() {
            if !line.is_char_boundary(cursor) {
                continue;
            }
            let found = world.complete(line, cursor);
            if let Err(problem) = check_spans(line, cursor, &found) {
                panic!("{problem}");
            }
        }
    }
}
