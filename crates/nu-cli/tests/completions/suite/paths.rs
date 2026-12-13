//! Where files are offered: where a path is taken, and nowhere else. A shell that falls back to
//! files wherever it knows nothing better offers them in conditions, numbers and strings.

use super::shell::{Shell, dir};
use rstest::rstest;

const FILE: &str = "zz-file.txt";
const DIR: &str = "zz-dir";

/// Which of the files of the directory are offered.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Files {
    /// Files and directories.
    All,
    /// Only directories.
    Directories,
    /// Neither.
    None,
}

/// A directory with [`FILE`] and [`DIR`] in it, and commands that take every kind of argument.
fn shell() -> Shell {
    Shell::new()
        .with_files(&[
            FILE,
            &format!("{DIR}/"),
            "other.md",
            "notes/inner.txt",
            "crates/cli/src/completer.rs",
            "crates/cli/src/completions/",
            "crates/cmd-plugin/src/commands/",
        ])
        .with_source(
            "def untyped [a?] {}
             def two [a: string, b: path] {}
             def noargs [] {}
             def --wrapped wrapped [...rest] {}
             def declines [] { null }
             def declined [a?: string@declines] {}
             def declined-path [a?: path@declines] {}
             extern ext-declined [a?: string@declines, --at: path@declines]
             extern ext-declined-path [a?: path@declines]
             extern ext-string [a: string]
             extern ext-untyped [a]
             extern ext-bare []
             def typed-any [a: any] {}
             def typed-int [a?: int] {}
             def typed-string [a?: string] {}
             def typed-bool [a: bool] {}
             def typed-duration [a: duration] {}
             def typed-record [a: record] {}
             def typed-list [a: list] {}
             def typed-closure [a: closure] {}
             def typed-path [a?: path] {}
             def typed-glob [a: glob] {}
             def typed-directory [a: directory] {}
             def typed-oneof-path [a?: oneof<int, path>] {}
             def typed-oneof-plain [a: oneof<int, string>] {}
             def rest-path [...rest: path] {}
             def rest-int [...rest: int] {}
             def flag-int [--number: int] {}
             def flag-path [--path: path] {}",
        )
}

/// A path is taken by an argument that is one or may be one, by a program, and by a
/// redirection; wherever the command is.
#[rustfmt::skip]
const PATHS: &[&str] = &[
    // Commands of the shell that take a path.
    "ls ", "ls -l ", "open ", "source ", "cp ", "cp zz ", "mv ", "rm ", "touch ", "save ", "ls | save ",
    "ls | to json | save --force ", "glob ", "start ",
    // Arguments that are a path, or that may be anything.
    "typed-path ", "typed-glob ", "typed-oneof-path ", "rest-path ", "rest-path zz ", "flag-path --path ",
    "untyped ", "typed-any ", "ext-untyped ", "ext-bare ", "wrapped ", "wrapped --flag ", "two x ",
    // Arguments whose completer declines are left to their type, of a command and of a program.
    "declined-path ", "ext-declined-path ", "ext-declined --at ",
    // Programs, of which nothing is known.
    "^ls ", "^ls -l ", "git ", "some-program-nobody-has ", "some-program-nobody-has --flag ",
    "ls | each { |x| ^echo ",
    // Redirections.
    "ls > ", "ls out> ", "ls err> ", "ls out+err> ", "ls o> ", "ls e> ", "ls >> ", "echo hi out> ",
    "echo hi > ", "echo hi >> ", "print 1 > ", "(echo hi out> ",
    // A command in a block is the same command.
    "ls | each { ls ", "do { ls ", "def f [] { ls ", "if true { ls ", "try { ls ", "ls; ls ", "ls\nls ",
];

const DIRECTORIES: &[&str] = &["cd ", "typed-directory ", "cd zz", "ls | each { cd "];

#[rustfmt::skip]
const NONE: &[&str] = &[
    // Arguments of another type, and arguments there are none of.
    "typed-int ", "typed-string ", "typed-bool ", "typed-duration ", "typed-record ", "typed-list ",
    "typed-closure ", "typed-oneof-plain ", "two ", "rest-int ", "rest-int 1 ", "flag-int --number ",
    "ext-string ", "declined ", "ext-declined ", "str replace ", "noargs ", "typed-int 1 ", "cd zz-dir ", "cd zz-dir zz-dir ",
    "typed-int zz-f", "typed-string zz-f",
    // Commands that take values.
    "date now ", "ls | length ", "ls | first 1 ", "sleep 1sec ", "echo ", "echo hi ", "echo zz-f", "print ",
    "print hi ", "append ", "prepend ", "default ", "insert foo ", "upsert foo ", "update foo ", "find ",
    "compact ", "drop nth ", "sleep ",
    // What is assigned.
    "let x = ", "let x: int = ", "mut x = ", "const x = ", "$x = ", "$env.FOO = ", "mut x = 1; $x = ",
    "mut x = 1; $x += ", "alias foo = ", "let x = zz-f",
    // Keywords, before what they take.
    "for x in ", "if ", "if true { 1 } else if ", "while ", "while not ", "match 1 { ", "match 1 { 1 => ",
    // Operators and their operands.
    "1 + ", "1 == ", "'a' =~ ", "true and ", "not ", "! ", "2 + 3 ", "not true ", "1 2 ",
    "mut x = 1; $x = 2 ", "[1 2] ", "{a: 1} ", "1..3 ", "(ls | length) > ", "if (ls | length) > ", "if 1 > ",
    "while 1 < ", "1 + zz-f", "1 > ",
    // Conditions on rows.
    "ls | where name == ", "ls | where name =~ ", "ls | where name not-in ", "ls | where size > ",
    "ls | where size > 10mb and ", "ls | where size > 1kb and name == ", "ls | where not name == ",
    "ls | where ($it.name == ", "ls | where ", "ls | where name == dir ", "ls | where {|r| $r.name == ",
    "ls | where {|r| $r.size > ", "ls | each {|f| $f.name == ", "ls | each {|f| $f.name =~ ",
    "ls | par-each {|f| $f.name == ", "ls | reduce {|it, acc| $it.name == ",
    "ls | update name {|r| $r.name == ", "ls | each { $in.name == ", "ls | each { $in.size > ", "ls | each {|f| if $f.name == ",
    "ls | each {|f| if $f.type == dir and $f.name == ", "ls | each {|f| match $f.name { ",
    "ls | each {|f| match $f.name { 'a' => 1, _ if $f.name == ", "ls | get name | where $it == ",
    "ls | get name | each {|n| $n == ", "ls | try { $in | where name == ", "try { ls | where name == ",
    "do { ls | where name == ", "for x in (ls) { $x.name == ", "let rows = (ls); $rows | where name == ",
    "(ls | where name == ", "$\"abc (ls | where name == ",
    // Strings, numbers and what else is written out.
    "\"zz", "'zz", "\"zz-file ", "$\"zz", "$\"zz (ls | length) ", "$\"zz (ls | length) zz", "`zz-fi", "1sec",
    "1kb", "12", "-", "[1 2", "[zz", "{a: ", "{a: zz", "{zz", "$", "$z", "$env.",
    // Where a command begins.
    "(", "ls | ", "(ls | ", "do { ", "try { ", "ls | each {|x| ", "ls | each { ", "ls | each {|x| ls | ",
    "$\"abc (", "$\"abc (ls | ", "ls | where (", "ls; ", "1 | ",
];

/// What is offered of [`FILE`] and [`DIR`] as files: an offer that is described is a value that
/// happens to be spelled the same.
fn files_at(shell: &Shell, line: &str) -> Files {
    let asked = shell.at(line);
    let offered = |name: &str| {
        asked
            .offers
            .iter()
            .any(|offer| offer.value == name && offer.description.is_none())
    };
    match (offered(FILE), offered(&dir(DIR))) {
        (true, true) => Files::All,
        (false, true) => Files::Directories,
        (false, false) => Files::None,
        (true, false) => panic!("`{line}` offers the file and not the directory"),
    }
}

/// Files are offered where a path is taken, directories where a directory is, and neither
/// anywhere else.
#[rstest]
#[case::a_path(Files::All, PATHS)]
#[case::a_directory(Files::Directories, DIRECTORIES)]
#[case::anything_else(Files::None, NONE)]
fn files_are_offered_only_where_a_path_is_taken(#[case] files: Files, #[case] lines: &[&str]) {
    let shell = shell();
    let wrong: Vec<_> = lines
        .iter()
        .map(|line| (line, files_at(&shell, line)))
        .filter(|(_, offered)| *offered != files)
        .collect();
    assert!(wrong.is_empty(), "expected {files:?} at each of {wrong:#?}");
}

/// What is typed of a name finds the file, wherever a path is taken.
#[rstest]
fn what_is_typed_of_a_name_finds_the_file(
    #[values(
        "ls zz-f⌶",
        "open zz-f⌶",
        "typed-path zz-f⌶",
        "untyped zz-f⌶",
        "ls out> zz-f⌶",
        "ls out+err> zz-f⌶",
        "echo hi o+e> zz-f⌶",
        "def f [] { open zz-f⌶",
        "for x in [1] { open zz-f⌶",
        "(ls zz-f⌶"
    )]
    line: &str,
) {
    shell().at(line).offers(&[FILE]);
}

/// A path is followed through its directories, and what is typed of the last name finds what
/// is in the last directory.
#[test]
fn a_path_is_completed_in_its_last_directory() {
    shell()
        .at("open crates/cli/src/comp⌶")
        .offers(&["crates/cli/src/completer.rs", "crates/cli/src/completions/"]);
}

/// Where a directory is taken, what is typed of one finds the directory and nothing else: not a
/// command spelled like it, and nothing at all where there is none.
#[test]
fn only_a_directory_is_offered_where_one_is_taken() {
    Shell::new().at("cd cr⌶").offers_nothing();
    let shell = Shell::new().with_files(&["crates/", "cr.txt"]);
    shell.at("cd cr⌶").offers(&[&dir("crates")]);
}
