//! Completion over what flows down a pipeline: the columns of the rows piped in, the commands
//! that take what is piped, and, where the pipeline only reads, the data it holds.
//!
//! Run them with `cargo test -p nu-cli --test tests -- completions::pipelines`.

use super::harness::*;
use nu_cli::CompletionEngine;
use proptest::prelude::*;

/// The columns of `ls`, with the types it declares.
const LS_COLUMNS: [(&str, &str); 4] = [
    ("name", "string"),
    ("type", "string"),
    ("size", "filesize"),
    ("modified", "datetime"),
];

/// A world whose files are named like the columns it lists, so that a path offered where a
/// column is wanted cannot pass for one.
fn world() -> World {
    World::new(&["name.txt", "size.log", "type/", "modified", "other.md"]).expect("ordinary names")
}

/// What is offered at the end of `line`, in order, as `(value, description)`.
fn described(world: &mut World, line: &str) -> Vec<(String, String)> {
    world
        .complete_at_end(line)
        .into_iter()
        .map(|found| (found.value, found.description.unwrap_or_default()))
        .collect()
}

/// [`described`], with the description of a column cut to its type: where the data of the
/// pipeline can be read, a column is also described by a sample (`string · name.txt`).
fn offered(world: &mut World, line: &str) -> Vec<(String, String)> {
    described(world, line)
        .into_iter()
        .map(|(value, description)| {
            let ty = description.split(" · ").next().unwrap_or_default();
            (value, ty.to_owned())
        })
        .collect()
}

/// How the pipeline before the cursor of `line` was evaluated, as `debug complete` tells it:
/// the `(outcome, error)` of each evaluation. The cache `debug complete` keeps lasts a few
/// seconds, so a line that is traced twice is evaluated once.
fn evaluations(world: &World, line: &str) -> Vec<(String, String)> {
    let source = format!(
        "debug complete '{line}|' | get sources | where name == evaluation \
         | each {{|s| [$s.outcome, ($s.error | default '' | into string)]}}"
    );
    let found = world.eval(&source).expect("debug complete runs");
    found
        .into_list()
        .expect("a list of evaluations")
        .into_iter()
        .map(|pair| {
            let pair = pair.into_list().expect("an outcome and its reason");
            let text = |at: usize| pair[at].coerce_str().expect("text").into_owned();
            (text(0), text(1))
        })
        .collect()
}

/// `columns` as `offered` gives them.
fn expect(columns: &[(&str, &str)]) -> Vec<(String, String)> {
    columns
        .iter()
        .map(|(name, ty)| (name.to_string(), ty.to_string()))
        .collect()
}

/// The values offered at the end of `line`.
fn values_at(world: &mut World, line: &str) -> Vec<String> {
    offered(world, line)
        .into_iter()
        .map(|(value, _)| value)
        .collect()
}

#[test]
fn a_condition_names_the_columns_of_what_is_piped() {
    let mut world = world();
    // Each column is described by its type, in the order the table has them.
    for line in [
        "ls | where ",
        "ls | where size > 1kb and ",
        "ls | where name == 'a' or ",
    ] {
        assert_eq!(offered(&mut world, line), expect(&LS_COLUMNS), "{line}");
    }
    assert_eq!(
        offered(&mut world, "ls | where si"),
        expect(&[("size", "filesize")])
    );
    // After a column the operators that fit its type, and after the operator a value.
    let size = values_at(&mut world, "ls | where size ");
    assert!(size.contains(&"*".to_owned()) && !size.contains(&"starts-with".to_owned()));
    let name = values_at(&mut world, "ls | where name ");
    assert!(name.contains(&"starts-with".to_owned()) && !name.contains(&"*".to_owned()));
    assert_eq!(
        values_at(&mut world, "ls | where modified > ")
            .first()
            .map(String::as_str),
        Some("(date now) - 1hr"),
    );
}

#[test]
fn arguments_that_name_columns_offer_them() {
    let mut world = world();
    for command in [
        "sort-by", "select", "reject", "get", "group-by", "update", "upsert", "insert", "move",
        "uniq-by",
    ] {
        let line = format!("ls | {command} ");
        assert_eq!(offered(&mut world, &line), expect(&LS_COLUMNS), "{line}");
    }
    // The second argument of `default`, and the value of a flag that names a column.
    for line in ["ls | default 0 ", "ls | move --after "] {
        assert_eq!(offered(&mut world, line), expect(&LS_COLUMNS), "{line}");
    }
    assert_eq!(
        values_at(&mut world, "ls | sort-by size --reverse "),
        values_at(&mut world, "ls | sort-by size ")
    );
}

#[test]
fn the_type_flows_down_the_pipeline() {
    let mut world = world();
    world
        .run("def lsw [] { ls | sort-by type }")
        .expect("definition");
    let cases = [
        ("{a: 1, b: 2} | get ", expect(&[("a", "int"), ("b", "int")])),
        // A custom command that declares no output has the output of its body.
        ("lsw | where ", expect(&LS_COLUMNS)),
        // Filters pass the columns on.
        (
            "ls | where size > 1kb | sort-by size | first 3 | get ",
            expect(&LS_COLUMNS),
        ),
        // `select` and `reject` narrow them, `insert` adds one.
        (
            "ls | select name size | get ",
            expect(&[("name", "string"), ("size", "filesize")]),
        ),
        ("ls | reject name | where ", expect(&LS_COLUMNS[1..])),
        (
            "ls | insert ext 'md' | where ex",
            expect(&[("ext", "string")]),
        ),
        // A variable that holds rows.
        ("let rows = ls; $rows | get ", expect(&LS_COLUMNS)),
        (
            "let rows = [[a b]; [1 'x']]; $rows | get ",
            expect(&[("a", "int"), ("b", "string")]),
        ),
    ];
    for (line, expected) in cases {
        assert_eq!(offered(&mut world, line), expected, "{line}");
    }
    // `each` makes something else of the rows, so nothing is known of what comes out.
    assert!(offered(&mut world, "ls | each {|r| $r.name} | where ").is_empty());
    // And nothing is piped into the first command.
    assert!(offered(&mut world, "where ").is_empty());
}

#[test]
fn a_closure_names_the_columns_of_its_row() {
    let mut world = world();
    let x = expect(&[("x", "int")]);
    for line in [
        "[{x: 1}] | each {|r| $r.",
        "[{x: 1}] | each { $in.",
        "[{x: 1}] | where {|r| $r.",
        "[{x: 1}] | update x {|r| $r.",
        "[{x: 1}] | sort-by --custom {|a, b| $a.",
        "[{x: 1}] | each {|r| $r | get ",
    ] {
        assert_eq!(offered(&mut world, line), x, "{line}");
    }
    // `$in` outside a closure is all the rows.
    assert_eq!(offered(&mut world, "ls | $in."), expect(&LS_COLUMNS));
}

/// A completer that declares `place` is told what is piped into the command, and its columns.
#[test]
fn a_completer_is_told_what_is_piped() {
    let mut world = world();
    world
        .run(
            "def input [place: record] {
                 [$place.input.type, ($place.input.columns? | default [] | get name | str join '+')]
             }
             def foo [x: string@input] {}",
        )
        .expect("definitions");
    let cases = [
        ("foo ", vec!["", "nothing"]),
        ("[1 2] | foo ", vec!["", "list<int>"]),
        (
            "ls | foo ",
            vec![
                "name+type+size+modified",
                "table<name: string, type: string, size: filesize, modified: datetime>",
            ],
        ),
    ];
    for (line, expected) in cases {
        let mut found = values_at(&mut world, line);
        found.sort();
        assert_eq!(found, expected, "{line}");
    }
}

/// Commands that take a table rank ahead of those that take nothing piped, none is left out, and
/// `--explain` can say why.
#[test]
fn commands_that_take_the_piped_type_rank_first() {
    let mut world = world();
    world
        .set_path_executables(&["fd", "fs"])
        .expect("executables");
    let line = "ls | where size > 1kb | f";
    let found = values_at(&mut world, line);
    let at = |name: &str| found.iter().position(|value| value == name);
    for table in ["first", "find", "flatten"] {
        for other in ["fd", "fs", "for"] {
            let (Some(table_at), Some(other_at)) = (at(table), at(other)) else {
                panic!("`{table}` and `{other}` are both offered, in {found:?}");
            };
            assert!(
                table_at < other_at,
                "`{table}` before `{other}` in {found:?}"
            );
        }
    }

    // The editor completes from the parse its highlighter made of the line.
    let mut session = world.sharing_session();
    session.paint(line, line.len());
    // Compared by what is shown: the editor's `debug profile` opens its closure once taken.
    let painted: Vec<String> = session
        .complete(line, line.len())
        .into_iter()
        .map(|found| found.display)
        .collect();
    assert_eq!(painted, found);

    // The ranking says why, as `commandline complete --explain` reports it.
    let engine = CompletionEngine::new(&world.engine, &world.stack);
    let fits = |line: &str, name: &str| {
        engine
            .fetch_completions_at(line, line.len())
            .into_iter()
            .find(|found| found.suggestion.value == name)
            .and_then(|found| found.score)
            .map(|score| score.fits)
    };
    assert!(fits(line, "first") > Some(0));
    assert_eq!(fits(line, "for"), Some(0));
    // Where nothing is piped, no command fits better than another.
    assert_eq!(fits("f", "first"), Some(0));
}

proptest! {
    /// A site that wants a column never offers a path, and offers only columns the rows have,
    /// whatever has been typed.
    #[test]
    fn a_column_site_never_offers_a_path(
        command in prop::sample::select(vec![
            "where", "select", "reject", "get", "sort-by", "group-by", "update", "upsert",
            "insert", "move", "uniq-by", "default 0", "move --after", "$in.", "each {|r| $r.",
        ]),
        typed in "[a-z]{0,3}(\\.[a-z]{0,3})?",
    ) {
        let mut world = world();
        // `$in.` and a closure's row are joined to what is typed with no space.
        let separator = if command.ends_with('.') { "" } else { " " };
        let line = format!("ls | {command}{separator}{typed}");
        let columns: Vec<&str> = LS_COLUMNS.iter().map(|(name, _)| *name).collect();
        for value in values_at(&mut world, &line) {
            prop_assert!(
                columns.contains(&value.as_str()),
                "{line:?} offers {value:?}, which is not a column"
            );
        }
    }
}

/// A command that ends in a branch outputs what its branches agree on: the user's own `ls`,
/// which wraps the builtin in `if`/`else`, still gives the builtin's columns, as do `match`
/// and `try`.
#[test]
fn the_type_flows_through_branches() {
    let mut world = world();
    world
        .run(
            "alias ls-builtin = ls
             def ls [...args: glob] {
               if ($args | is-empty) {
                 ls-builtin --all | sort-by type name
               } else {
                 ls-builtin --all ...$args | sort-by type name
               }
             }
             def pick [n: int] { match $n { 1 => { ls-builtin }, _ => null } }
             def guarded [] { try { ls-builtin } catch { [] } }",
        )
        .expect("definitions");
    for line in ["ls | where ", "pick 1 | where ", "guarded | where "] {
        assert_eq!(offered(&mut world, line), expect(&LS_COLUMNS), "{line}");
    }
    // `--long` adds its columns.
    let long = values_at(&mut world, "ls-builtin --long | get ");
    assert!(
        long.contains(&"mode".to_owned()) && long.contains(&"name".to_owned()),
        "{long:?}"
    );
}

/// A world with a TOML file to open, besides the files `world` has.
fn world_with_toml() -> World {
    let world = world();
    std::fs::write(
        world.cwd().join("fixture.toml"),
        "[package]\nname = \"fixture\"\nversion = \"1.0.0\"\n\n[dependencies]\nserde = \"1\"\n",
    )
    .expect("a fixture to write");
    world
}

#[test]
fn a_condition_offers_the_values_of_its_column() {
    let mut world = world();
    // Four files and a directory: the value most rows have first, and how many have it.
    let expected = vec![
        ("file".to_owned(), "4 rows".to_owned()),
        ("dir".to_owned(), "1 row".to_owned()),
    ];
    for line in [
        "ls | where type == ",
        "ls | where type != ",
        "ls | where size >= 0 and type == ",
        "ls | where not type == ",
    ] {
        assert_eq!(described(&mut world, line), expected, "{line}");
    }
    // What is typed narrows them, in a quote too.
    for line in [
        "ls | where type == d",
        "ls | where type == \"d",
        "ls | where type == 'd",
    ] {
        assert_eq!(values_at(&mut world, line), ["dir"], "{line}");
    }
    // Only the strings fit the operators that match text, and only the numbers those that order.
    let mixed = "[[a]; [x] [1] [2.5]] | where a ";
    assert_eq!(values_at(&mut world, &format!("{mixed}=~ ")), ["x"]);
    assert_eq!(values_at(&mut world, &format!("{mixed}> ")), ["1", "2.5"]);
    assert_eq!(
        values_at(&mut world, &format!("{mixed}== ")),
        ["x", "1", "2.5"]
    );
    // Once the condition has its value, what joins it to the next.
    assert_eq!(
        values_at(&mut world, "ls | where type == dir "),
        ["and", "or", "xor"]
    );
}

#[test]
fn a_value_is_spelled_so_that_it_means_what_the_data_has() {
    let mut world = world();
    // Text that needs it is quoted; numbers, booleans and sizes are literals of their own type,
    // and a string that reads as one of those is quoted so it stays a string.
    let table = "[[a]; [x] ['y y'] ['1'] ['true'] [x] [\"it's\"]] | where a == ";
    assert_eq!(
        values_at(&mut world, table),
        ["x", "'y y'", "'1'", "'true'", "`it's`"]
    );
    let numbers = "[[n]; [3] [3] [5] [true]] | where n == ";
    assert_eq!(values_at(&mut world, numbers), ["3", "5", "true"]);
    let sizes = "[[s]; [4kb] [1mb] [4kb]] | where s > ";
    assert_eq!(values_at(&mut world, sizes), ["4000b", "1000000b"]);
}

#[test]
fn a_wall_of_values_is_not_a_choice() {
    let mut world = world();
    let table = |cell: &dyn Fn(usize) -> String| {
        let rows: Vec<String> = (1..=60).map(|i| format!("[{}]", cell(i))).collect();
        format!("[[a]; {}] | where a == ", rows.join(" "))
    };
    // Dates are never offered, nor numbers when there are many.
    assert!(values_at(&mut world, "ls | where modified == ").is_empty());
    assert!(values_at(&mut world, &table(&|i| i.to_string())).is_empty());
    // Text is offered, the most common first, fifty at a time until something is typed.
    let words = table(&|i| format!("w{i}"));
    assert_eq!(values_at(&mut world, &words).len(), 50);
    assert_eq!(values_at(&mut world, &format!("{words}w60")), ["w60"]);
}

/// A key is described by its type; what its cells hold is its preview's to show.
#[test]
fn a_key_is_described_by_its_type() {
    let mut world = world_with_toml();
    let keys = |found: Vec<(String, String)>| found;
    assert_eq!(
        keys(described(&mut world, "open fixture.toml | get ")),
        [
            ("package".to_owned(), "record".to_owned()),
            ("dependencies".to_owned(), "record".to_owned()),
        ]
    );
    assert_eq!(
        keys(described(&mut world, "open fixture.toml | get package.")),
        [
            ("name".to_owned(), "string".to_owned()),
            ("version".to_owned(), "string".to_owned()),
        ]
    );
    // A cell path on a subexpression reads the same data.
    assert_eq!(
        values_at(&mut world, "(open fixture.toml).dependencies."),
        ["serde"]
    );
    // A table's columns say what a row has, in the order it has them.
    let columns = described(&mut world, "ls | get ");
    let types: Vec<&str> = (columns.iter())
        .map(|(_, description)| description.as_str())
        .collect();
    assert_eq!(types, ["string", "string", "filesize", "datetime"]);
}

#[test]
fn the_keys_are_known_only_by_reading() {
    let mut world = world_with_toml();
    // Nothing declares what a file or a grouping holds.
    for (line, expected) in [
        ("open fixture.toml | get ", vec!["package", "dependencies"]),
        ("open fixture.toml | get package.", vec!["name", "version"]),
        (
            "open fixture.toml | select ",
            vec!["package", "dependencies"],
        ),
        ("ls | group-by type | get ", vec!["file", "dir"]),
        (
            "[[a b]; [1 2]] | transpose | get ",
            vec!["column0", "column1"],
        ),
    ] {
        let mut found = values_at(&mut world, line);
        let mut expected = expected;
        found.sort();
        expected.sort();
        assert_eq!(found, expected, "{line}");
    }
    // A file that is not there, or is not data, gives nothing and a reason.
    assert!(values_at(&mut world, "open nothing.toml | get ").is_empty());
    assert_eq!(
        evaluations(&world, "open nothing.toml | get ")[0].0,
        "refused"
    );
}

#[test]
fn a_pipeline_that_may_write_is_not_run() {
    let mut world = world();
    world
        .run(
            "alias ls-builtin = ls
             def ls [...args: glob] {
               if ($args | is-empty) {
                 ls-builtin --all | sort-by type name
               } else {
                 ls-builtin --all ...$args | sort-by type name
               }
             }
             def --env lsd [] { cd .; ls-builtin }",
        )
        .expect("definitions");
    // The user's `ls` only reads, so it runs; one that changes the environment does not, and its
    // type still names the columns.
    assert_eq!(evaluations(&world, "ls | where type == ")[0].0, "ran");
    assert_eq!(
        values_at(&mut world, "ls | where type == "),
        ["file", "dir"]
    );
    let evaluated = evaluations(&world, "lsd | where type == ");
    assert_eq!(evaluated.len(), 1);
    assert_eq!(evaluated[0].0, "refused");
    assert!(evaluated[0].1.contains("environment"), "{evaluated:?}");
    assert!(values_at(&mut world, "lsd | where type == ").is_empty());
    assert_eq!(
        values_at(&mut world, "lsd | where ").len(),
        LS_COLUMNS.len()
    );
    // An alias of the builtin is the builtin.
    assert_eq!(
        evaluations(&world, "ls-builtin | where type == ")[0].0,
        "ran"
    );
    assert_eq!(
        values_at(&mut world, "ls-builtin | where type == "),
        ["file", "dir"]
    );

    // Whatever may write, run other code or reach out, anywhere before the cursor, is refused.
    for line in [
        "rm other.md | where type == ",
        "ls-builtin | save out.txt | where type == ",
        "ls-builtin out> out.txt | where type == ",
        "ls-builtin | where name == (rm other.md) | where type == ",
        "ls-builtin | each {|f| $f.name} | where name == ",
        "^ls | where type == ",
        "http get https://example.com | get ",
        "open https://example.com/a.json | get ",
        "history --clear | get ",
    ] {
        let evaluated = evaluations(&world, line);
        assert_eq!(
            evaluated
                .iter()
                .map(|(outcome, _)| outcome.as_str())
                .collect::<Vec<_>>(),
            ["refused"],
            "{line}"
        );
        assert!(values_at(&mut world, line).is_empty(), "{line}");
    }
    assert!(world.cwd().join("other.md").exists());
    assert!(!world.cwd().join("out.txt").exists());
}

#[test]
fn a_second_ask_reads_again_only_once_the_file_changed() {
    let world = world_with_toml();
    let line = "open fixture.toml | get ";
    // One long-lived completer, as the editor has: the answer is kept between asks.
    let mut session = world.session();
    let found = session.complete(line, line.len());
    assert_eq!(values(&found), ["package", "dependencies"]);
    let evaluated = evaluations(&world, line);
    assert_eq!(evaluated[0].0, "cached");

    // `open` noted the file it read: once it changes, it is read again.
    std::fs::write(world.cwd().join("fixture.toml"), "[other]\nx = 1\n").expect("a rewrite");
    let again = session.complete(line, line.len());
    assert_eq!(values(&again), ["other"]);
}

#[test]
fn the_columns_follow_a_rename() {
    let mut world = world();
    let names = |world: &mut World, line: &str| values_at(world, line);
    for (line, expected) in [
        (
            "ls | rename foo | each {|r| $r.",
            vec!["foo", "type", "size", "modified"],
        ),
        (
            "ls | rename --column {name: nom, size: bytes} | each {|r| $r.",
            vec!["nom", "type", "bytes", "modified"],
        ),
        // More names than columns are ignored.
        (
            "ls | rename a b c d e | each {|r| $r.",
            vec!["a", "b", "c", "d"],
        ),
        // Read from the data, the same.
        (
            "ls | rename foo | get ",
            vec!["foo", "type", "size", "modified"],
        ),
    ] {
        assert_eq!(names(&mut world, line), expected, "{line}");
    }
    // The names a block makes are not known.
    assert!(
        names(
            &mut world,
            "ls | rename --block {str upcase} | each {|r| $r."
        )
        .is_empty()
    );
}

#[test]
fn a_negated_condition_names_the_columns() {
    let mut world = world();
    for line in [
        "ls | where not ",
        "ls | where size > 1kb and not ",
        "ls | where not size > 1kb and ",
        "ls | where not (size > 1kb) or not ",
    ] {
        assert_eq!(offered(&mut world, line), expect(&LS_COLUMNS), "{line}");
    }
    assert_eq!(
        offered(&mut world, "ls | where not si"),
        expect(&[("size", "filesize")])
    );
}

#[test]
fn the_system_commands_declare_their_columns() {
    let mut world = world();
    world
        .run(
            "def input [place: record] {
                 $place.input.columns? | default [] | get name
             }
             def foo [x: string@input] {}",
        )
        .expect("definitions");
    for (line, column) in [
        ("sys host | foo ", "hostname"),
        ("sys mem | foo ", "swap used"),
        ("sys temp | foo ", "temp"),
        ("sys users | foo ", "groups"),
        ("sys disks | foo ", "mount"),
        ("sys cpu | foo ", "brand"),
        ("sys net | foo ", "name"),
    ] {
        let found = values_at(&mut world, line);
        assert!(found.iter().any(|name| name == column), "{line}: {found:?}");
    }
    // And a record's keys are read off it.
    let host = values_at(&mut world, "sys host | get ");
    assert!(host.contains(&"hostname".to_owned()), "{host:?}");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Where the type that flows and the data both say what the columns are, they say the same:
    /// a closure's row is named by the type, `get` by the data.
    #[test]
    fn the_data_and_the_type_name_the_same_columns(
        pipeline in prop::sample::select(vec![
            "ls",
            "ls | select name size",
            "ls | reject name",
            "ls | sort-by size | first 2",
            "ls | insert x 1",
            "ls | enumerate",
            "ls | rename a b",
            "ls | rename --column {name: n}",
            "ls | where size >= 0",
            "ls | skip 1 | take 2",
            "ls | uniq-by type",
            "ls | reverse | compact",
            "ls | append {name: x}",
            "ls | select name | insert y 2 | rename z",
            "[[a b]; [1 2]]",
            "[[a b]; [1 2]] | insert c 3 | rename x",
        ]),
    ) {
        let mut world = world();
        let from_type = values_at(&mut world, &format!("{pipeline} | each {{|r| $r."));
        let from_data = values_at(&mut world, &format!("{pipeline} | get "));
        prop_assert!(!from_type.is_empty(), "{pipeline}: the type says nothing");
        let evaluated = evaluations(&world, &format!("{pipeline} | get "));
        // Read by `values_at` already, and kept for the session until the directory changes.
        prop_assert!(
            matches!(evaluated[0].0.as_str(), "ran" | "cached"),
            "{}: not read",
            pipeline
        );
        prop_assert_eq!(from_type, from_data, "{}", pipeline);
    }
}
