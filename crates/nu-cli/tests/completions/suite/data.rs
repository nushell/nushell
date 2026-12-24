//! The values a column holds, offered where the column is compared. They are read from what the
//! line before the cursor holds (its literals, its variables and their cell paths), and nothing on
//! the line is ever run to find them.

use super::{laws, shell::Shell};
use rstest::rstest;

/// Two files and a directory, listed into `$files`, and a definition and an alias that give a
/// table.
fn shell() -> Shell {
    Shell::new()
        .with_files(&["alpha.txt", "beta.md", "gamma/"])
        .with_source(
            "def people [] { [[name kind]; [ann person] [bob person] [ann person]] }
             alias people-too = people
             let files = (ls)
             let kept = ($files | where type == dir)",
        )
}

/// What `debug complete` says became of reading the line before the cursor.
fn evaluation(shell: &Shell, line: &str) -> String {
    shell.eval(&format!(
        "debug complete r#'{line}|'# | get sources | where name == evaluation | get outcome | str join ','"
    ))
}

/// A value is offered with how many rows hold it, the most common first, wherever the column
/// is compared for being equal.
#[rstest]
#[case::equal("$files | where type == ⌶")]
#[case::not_equal("$files | where type != ⌶")]
#[case::in_a_later_condition("$files | where size >= 0 and type == ⌶")]
#[case::negated("$files | where not type == ⌶")]
#[case::after_a_bar_on_a_new_line("$files\n| where type == ⌶")]
#[case::in_what_is_assigned("let kept = ($files | where type == ⌶")]
fn a_value_is_offered_with_how_many_rows_hold_it(#[case] line: &str) {
    shell()
        .at(line)
        .describes(&[("file", "2 rows"), ("dir", "1 row")]);
}

/// The values are those of the rows that reach the comparison, of the type the operator takes,
/// spelled so that they read back as what they are.
#[rstest]
#[case::what_is_typed_of_one("$files | where type == d⌶", &["dir"])]
#[case::typed_in_double_quotes("$files | where type == \"d⌶", &["dir"])]
#[case::typed_in_single_quotes("$files | where type == 'd⌶", &["dir"])]
#[case::text_for_a_pattern("[[a]; [x] [1] [2.5]] | where a =~ ⌶", &["x"])]
#[case::numbers_for_an_order("[[a]; [x] [1] [2.5]] | where a > ⌶", &["1", "2.5"])]
#[case::text_that_would_read_as_something_else(
    "[[a]; [x] ['y y'] ['1'] ['true'] [x] [\"it's\"]] | where a == ⌶",
    &["x", "'y y'", "'1'", "'true'", "`it's`"]
)]
#[case::sizes_in_one_unit("[[s]; [4kb] [1mb] [4kb]] | where s > ⌶", &["4000b", "1000000b"])]
#[case::one_that_is_written_once("[[s]; [160b] [164b]] | where s == 160b⌶", &["160b"])]
#[case::no_moment_in_time("$files | where modified == ⌶", &[])]
#[case::rows_that_were_kept("$kept | where name == ⌶", &["gamma"])]
fn the_values_of_a_column_are_offered(#[case] line: &str, #[case] values: &[&str]) {
    shell().at(line).lists(values);
}

/// A condition that is finished goes on with a word that joins another to it.
#[test]
fn a_finished_condition_goes_on_with_a_joining_word() {
    shell()
        .at("$files | where type == dir ⌶")
        .lists(&["and", "or", "xor"]);
}

/// A row is the same row inside every closure and block it is handed to, so what its column
/// holds is known there too.
#[rstest]
fn a_row_of_a_closure_has_the_values_of_the_table(
    #[values(
        "$files | where {|r| $r.type == ⌶",
        "$files | where {|r| $r.size > 0b and $r.type == ⌶",
        "$files | each {|f| $f.type == ⌶",
        "$files | each {|f| if $f.type == ⌶",
        "$files | each {|f| while $f.type != ⌶",
        "$files | par-each { $in.type == ⌶",
        "$files | reduce {|it, acc| $it.type == ⌶",
        "$files | all {|f| $f.type == ⌶",
        "$files | any {|f| $f.type == ⌶",
        "$files | group-by {|f| $f.type == ⌶",
        "$files | chunk-by {|f| $f.type == ⌶",
        "$files | skip while {|f| $f.type == ⌶",
        "$files | take while {|f| $f.type == ⌶",
        "$files | update name {|f| $f.type == ⌶",
        "try { $files } catch { $files | where type == ⌶",
        "$files | try { $in | where type == ⌶",
        "$files | do { where type == ⌶",
        "if ($files | length) > 1 { $files | where type == ⌶",
        "for x in ($files) { $x.type == ⌶",
        "for x in ($files) { if $x.type == ⌶",
        "let rows = $files; $rows | each {|r| $r.type == ⌶",
        "const rows = [[type]; [file] [dir] [file]]; $rows | where type == ⌶",
        "$files | each {|f| match $f.type { ⌶",
        "$files | each {|f| match $f.type { 'dir' => 1, ⌶",
        "$files | each {|f|\n  match $f.type {\n    'dir' => 1\n    ⌶",
        "$files | each {|f| match $f.type { 'dir' => 1, _ if $f.type == ⌶"
    )]
    line: &str,
) {
    shell().at(line).lists(&["file", "dir"]);
}

/// A row is a row of what the closure is handed, as a variable holds it.
#[rstest]
#[case::it("$files | where ($it.name == ⌶", &["alpha.txt", "beta.md", "gamma"])]
#[case::rows_of_a_variable("$kept | each {|k| $k.name == ⌶", &["gamma"])]
#[case::what_is_typed_of_a_pattern("$files | each {|f| match $f.type { d⌶", &["dir"])]
#[case::no_pattern_where_an_arm_has_its_value("$files | each {|f| match $f.type { 'dir' => ⌶", &[])]
fn a_row_is_what_reaches_the_closure(#[case] line: &str, #[case] values: &[&str]) {
    shell().at(line).lists(values);
}

/// A column with more values than a menu shows offers the first of them, and all of those
/// that match once something is typed. Numbers that are all different say nothing of what the
/// next will be, and are not offered.
#[test]
fn a_column_of_many_values_offers_a_menu_of_them() {
    const SHOWN: usize = 50;
    let rows = |before: &str| -> String { (1..=60).map(|n| format!("[{before}{n}] ")).collect() };
    let shell = shell();
    let words = shell.at(&format!("[[a]; {}] | where a == ⌶", rows("w")));
    assert_eq!(words.offers.len(), SHOWN);
    shell
        .at(&format!("[[a]; {}] | where a == w60⌶", rows("w")))
        .lists(&["w60"]);
    shell
        .at(&format!("[[a]; {}] | where a == ⌶", rows("")))
        .offers(&[]);
    let wrapped = shell.at("(1..5000 | wrap n) | where n == ⌶");
    assert!(wrapped.offers.len() <= SHOWN, "{:?}", wrapped.values());
}

/// Where reading the rows would run something, a column is compared with what the command that
/// gives it says it holds, however it is reached, and with a measure of its type to begin with.
#[rstest]
#[case::its_words("ls | where type == ⌶", &["file", "dir", "symlink"])]
#[case::a_word_with_a_space("ls | where type == 'char⌶", &["'char device'"])]
#[case::a_list_of_them("ls | where type in [⌶", &["file", "dir"])]
#[case::through_filters("ls | where size > 1kb | sort-by name | where type != ⌶", &["file", "dir"])]
#[case::through_a_definition("mine | where type == ⌶", &["file", "dir"])]
#[case::one_that_may_be_empty("ps | where status == ⌶", &["Running", "Sleeping"])]
#[case::of_another_command("which ls | where type == ⌶", &["external", "built-in"])]
#[case::a_size("ls | where size > ⌶", &["1kb", "1mb"])]
#[case::a_size_that_may_be_unknown("ps | where mem > ⌶", &["1kb", "1mb"])]
#[case::a_date("ls | where modified > ⌶", &["(date now) - 1day"])]
#[case::any_text("ls | where name == ⌶", &[])]
fn a_column_is_compared_with_what_its_command_says_of_it(
    #[case] line: &str,
    #[case] values: &[&str],
) {
    let shell = shell().with_source("def mine [] { ls | sort-by type name }");
    let asked = shell.at(line);
    asked.includes(values);
    let read = asked.offers.iter().filter(|o| o.kind().contains("row"));
    assert_eq!(read.count(), 0, "`{line}` says how many rows hold a value");
    if values.is_empty() {
        asked.offers(&[]);
    }
}

/// Nothing on the line is run to find what to offer, however harmless: a command, a definition,
/// an alias or a program before the cursor leaves nothing to read, and what a command would
/// have changed is as it was.
#[rstest]
fn a_command_on_the_line_is_never_run(
    #[values(
        "ls | where type == ",
        "people | where name == ",
        "people-too | where name == ",
        "[[a b]; [1 2]] | transpose | get ",
        "open fixture.toml | get ",
        "rm beta.md | where type == ",
        "ls | save out.txt | where type == ",
        "ls out> out.txt | where type == ",
        "$files | where name == (rm beta.md) | where type == ",
        "^ls | where type == ",
        "http get https://example.com | get "
    )]
    line: &str,
) {
    let shell = shell();
    shell.write("fixture.toml", "[package]\nname = 'fixture'\n");
    assert_eq!(evaluation(&shell, line), "refused");
    let asked = shell.at(&format!("{line}⌶"));
    assert!(
        !asked.offers.iter().any(|o| o.kind().contains("row")),
        "`{line}` read rows"
    );
    assert!(shell.here().join("beta.md").exists());
    assert!(!shell.here().join("out.txt").exists());
}

/// A condition that has no parentheses and no block yet is still a condition.
#[test]
fn a_condition_without_its_block_is_completed() {
    let shell = shell();
    shell.at("let ok = true; while not $o⌶").includes(&["$ok"]);
    shell
        .at("let ok = true; while not $ok ⌶")
        .includes(&["==", "and"]);
}

/// The laws hold at every cursor of a line that has rows, closures and strings in it.
#[rstest]
#[case::two_conditions_on_a_row("$files | each {|f| $f.type == dir and $f.name == 'a' }")]
#[case::a_match_with_a_guard(
    "let rs = $files; $rs | each {|r| match $r.type { 'dir' => 1, _ if $r.name == 'x' => 2 } }"
)]
#[case::a_pipeline_in_a_string(
    "$\"abc ($files | where type == dir | get name | where $it == 'g') def\""
)]
fn the_laws_hold_at_every_cursor(#[case] line: &str) {
    let shell = shell();
    for cursor in 0..=line.len() {
        if let Err(broken) = laws::of_a_line(&shell, line, cursor) {
            panic!("{broken}");
        }
    }
}
