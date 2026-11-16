//! A path is offered only where one is meant: for the argument of a command that takes a path, a
//! glob or a directory, for what an external program or a command with an untyped parameter
//! (declared by the user) is given, and for the target of a redirection. Nowhere else: not for the
//! other types, not after an operator, not in a condition, not at the start of a statement.
//!
//! Every case is a line and whether files and directories are offered at its end. The files of the
//! world are named so that nothing but a path can be taken for one.
//!
//! Run them with `cargo test -p nu-cli --test tests -- completions::stray_paths`.

use super::harness::World;

/// The world's entries: a file and a directory that no command, column or value can be named like.
const FILE: &str = "zz-file.txt";
const DIRECTORY: &str = "zz-dir/";

/// Commands of every kind of parameter there is.
const SETUP: &str = "
    def untyped [a] {}
    def typed-any [a: any] {}
    def typed-int [a: int] {}
    def typed-string [a: string] {}
    def typed-bool [a: bool] {}
    def typed-duration [a: duration] {}
    def typed-record [a: record] {}
    def typed-list [a: list] {}
    def typed-closure [a: closure] {}
    def typed-path [a: path] {}
    def typed-glob [a: glob] {}
    def typed-directory [a: directory] {}
    def typed-oneof-path [a: oneof<int, path>] {}
    def typed-oneof-plain [a: oneof<int, string>] {}
    def two [a: string, b: path] {}
    def rest-path [...rest: path] {}
    def rest-int [...rest: int] {}
    def flag-int [--number: int] {}
    def flag-path [--path: path] {}
    def noargs [] {}
    def --wrapped wrapped [...rest] {}
    extern ext-string [a: string]
    extern ext-untyped [a]
    extern ext-bare []
";

/// Whether `line` is completed with the path of the world's file or directory, and whether it is
/// completed with only directories (so the file is not among them).
fn paths_at_end(world: &mut World, line: &str) -> (bool, bool) {
    let found = world.complete_at_end(line);
    // A value read from the listing (`ls | where name == `) can be a file's name, and is described
    // by the number of rows that have it; a path is not described.
    let has = |name: &str| {
        (found.iter()).any(|candidate| candidate.value == name && candidate.description.is_none())
    };
    (has(FILE), has(DIRECTORY))
}

/// The lines that offer the file and the directory.
const PATHS: &[&str] = &[
    // Commands that take paths.
    "ls ",
    "ls -l ",
    "open ",
    "source ",
    "cp ",
    "cp zz ",
    "mv ",
    "rm ",
    "touch ",
    "save ",
    "ls | save ",
    "ls | to json | save --force ",
    "glob ",
    // A path, a glob, and what accepts one of them.
    "typed-path ",
    "typed-glob ",
    "typed-oneof-path ",
    "rest-path ",
    "rest-path zz ",
    "flag-path --path ",
    // An untyped parameter of a command the user declared may be a path.
    "untyped ",
    "typed-any ",
    "ext-untyped ",
    // An `extern` runs a program, which takes what it is given.
    "ext-bare ",
    "wrapped ",
    "wrapped --flag ",
    "two x ",
    // Programs, and what is not known to be a command at all.
    "^ls ",
    "^ls -l ",
    "git ",
    "some-program-nobody-has ",
    "some-program-nobody-has --flag ",
    "ls | each { |x| ^echo ",
    // The target of a redirection, wherever the line is.
    "ls > ",
    "ls out> ",
    "ls err> ",
    "ls out+err> ",
    "ls o> ",
    "ls e> ",
    "ls >> ",
    "echo hi out> ",
    "echo hi > ",
    "echo hi >> ",
    "print 1 > ",
    "(echo hi out> ",
    "ls | each { ls ",
    "do { ls ",
    "def f [] { ls ",
    "if true { ls ",
    "try { ls ",
    "ls; ls ",
    "ls\nls ",
];

/// The lines that offer the directory but not the file.
const DIRECTORIES: &[&str] = &["cd ", "typed-directory ", "cd zz", "ls | each { cd "];

/// The lines that offer neither.
const NONE: &[&str] = &[
    // Parameters of any other type.
    "typed-int ",
    "typed-string ",
    "typed-bool ",
    "typed-duration ",
    "typed-record ",
    "typed-list ",
    "typed-closure ",
    "typed-oneof-plain ",
    "two ",
    "rest-int ",
    "rest-int 1 ",
    "flag-int --number ",
    "ext-string ",
    // More arguments than the command takes.
    "noargs ",
    "typed-int 1 ",
    "cd zz-dir ",
    "cd zz-dir zz-dir ",
    "date now ",
    "ls | length ",
    "ls | first 1 ",
    "sleep 1sec ",
    // Builtin commands whose `any` is a value, not a path.
    "echo ",
    "echo hi ",
    "print ",
    "print hi ",
    "append ",
    "prepend ",
    "default ",
    "insert foo ",
    "upsert foo ",
    "update foo ",
    "find ",
    "compact ",
    "drop nth ",
    "sleep ",
    // Assignments, declarations and the heads of statements that take an expression.
    "let x = ",
    "let x: int = ",
    "mut x = ",
    "const x = ",
    "$x = ",
    "$env.FOO = ",
    "mut x = 1; $x = ",
    "mut x = 1; $x += ",
    "for x in ",
    "if ",
    "if true { 1 } else if ",
    "while ",
    "match 1 { ",
    "match 1 { 1 => ",
    "alias foo = ",
    // After an operator, and after an expression that is done.
    "1 + ",
    "1 == ",
    "'a' =~ ",
    "true and ",
    "not ",
    "! ",
    "2 + 3 ",
    "not true ",
    "1 2 ",
    "mut x = 1; $x = 2 ",
    "[1 2] ",
    "{a: 1} ",
    "1..3 ",
    "(ls | length) > ",
    "if (ls | length) > ",
    "if 1 > ",
    "while 1 < ",
    // Conditions, and the closures they are in.
    "ls | where name == ",
    "ls | where name =~ ",
    "ls | where name not-in ",
    "ls | where size > ",
    "ls | where size > 1kb and name == ",
    "ls | where not name == ",
    "ls | where ($it.name == ",
    "ls | where ",
    "ls | where name == dir ",
    "ls | where {|r| $r.name == ",
    "ls | where {|r| $r.size > ",
    "ls | each {|f| $f.name == ",
    "ls | each {|f| $f.name =~ ",
    "ls | par-each {|f| $f.name == ",
    "ls | reduce {|it, acc| $it.name == ",
    "ls | update name {|r| $r.name == ",
    "ls | each { $in.name == ",
    "ls | each {|f| if $f.name == ",
    "ls | each {|f| if $f.type == dir and $f.name == ",
    "ls | each {|f| match $f.name { ",
    "ls | each {|f| match $f.name { 'a' => 1, _ if $f.name == ",
    "ls | get name | where $it == ",
    "ls | get name | each {|n| $n == ",
    "ls | try { $in | where name == ",
    "try { ls | where name == ",
    "do { ls | where name == ",
    "for x in (ls) { $x.name == ",
    "let rows = (ls); $rows | where name == ",
    "(ls | where name == ",
    "$\"abc (ls | where name == ",
    // Text being written, and values.
    "\"zz",
    "'zz",
    "\"zz-file ",
    "$\"zz",
    "$\"zz (ls | length) ",
    "$\"zz (ls | length) zz",
    "`zz-fi",
    "1sec",
    "1kb",
    "12",
    "-",
    "[1 2",
    "[zz",
    "{a: ",
    "{a: zz",
    "{zz",
    "(",
    "$",
    "$z",
    "$env.",
    // The start of a statement is for a command, in a block as at the top.
    "ls | ",
    "(ls | ",
    "do { ",
    "try { ",
    "ls | each {|x| ",
    "ls | each { ",
    "ls | each {|x| ls | ",
    "$\"abc (",
    "$\"abc (ls | ",
    "ls | where (",
    "ls; ",
    "1 | ",
];

#[test]
fn paths_are_offered_only_where_a_path_is_meant() {
    let mut world =
        World::new(&[FILE, DIRECTORY, "other.md", "notes/inner.txt"]).expect("ordinary names");
    world.run(SETUP).expect("the setup runs");

    for line in PATHS {
        assert_eq!(paths_at_end(&mut world, line), (true, true), "{line:?}");
    }
    for line in DIRECTORIES {
        assert_eq!(paths_at_end(&mut world, line), (false, true), "{line:?}");
    }
    for line in NONE {
        assert_eq!(paths_at_end(&mut world, line), (false, false), "{line:?}");
    }
}

/// The start of a statement in a block offers commands, as the start of a line does.
#[test]
fn the_start_of_a_statement_in_a_block_is_for_a_command() {
    let mut world = World::new(&[FILE]).expect("ordinary names");
    for line in [
        "(",
        "(ls | ",
        "do { ",
        "try { ",
        "ls | each {|x| ",
        "ls | each { ls | ",
        "if true { ",
        "$\"abc (",
    ] {
        let found: Vec<_> = (world.complete_at_end(line).into_iter())
            .map(|candidate| candidate.value)
            .collect();
        assert!(
            found.iter().any(|name| name == "ls") && found.iter().any(|name| name == "each"),
            "{line:?} offers {} things, not the commands",
            found.len()
        );
    }
    // A brace right against the cursor may open a record, not a block: no command is meant yet.
    for line in ["do {", "ls | each {|x|", "{a: "] {
        assert!(
            !world
                .complete_at_end(line)
                .iter()
                .any(|candidate| candidate.value == "ls"),
            "{line:?}"
        );
    }
}

/// What the path rule must not take away: a typed prefix still completes inside the argument of a
/// command that takes paths, in any block.
#[test]
fn a_prefix_still_completes_a_path_where_one_is_meant() {
    let mut world = World::new(&[FILE, DIRECTORY, "other.md"]).expect("ordinary names");
    world.run(SETUP).expect("the setup runs");
    for line in [
        "ls zz-f",
        "open zz-f",
        "typed-path zz-f",
        "untyped zz-f",
        "ls | each { ls zz-f",
        "ls out> zz-f",
        "ls | save zz-f",
        "(ls zz-f",
    ] {
        assert!(
            world
                .complete_at_end(line)
                .iter()
                .any(|candidate| candidate.value == FILE),
            "{line:?}"
        );
    }
    // A name that matches no path poorly: the closest are not offered for what is no path.
    for line in [
        "typed-int zz-f",
        "typed-string zz-f",
        "echo zz-f",
        "1 + zz-f",
        "let x = zz-f",
    ] {
        assert_eq!(paths_at_end(&mut world, line), (false, false), "{line:?}");
    }
}
