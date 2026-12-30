//! The columns of what a pipeline carries, offered wherever a column is named: read from the
//! commands before the cursor, through definitions, variables and closures.

use super::{laws, shell::Shell};
use proptest::prelude::*;
use rstest::rstest;

/// The columns of `ls` with their types, in the order of its table.
const LS: [(&str, &str); 4] = [
    ("name", "string"),
    ("type", "string"),
    ("size", "filesize"),
    ("modified", "datetime"),
];

/// A directory whose files are named as the columns of `ls` are: a place for a column that
/// offered files would be seen to.
fn shell() -> Shell {
    Shell::new().with_files(&["name.txt", "size.log", "type/", "modified", "other.md"])
}

/// A condition on a row names a column wherever a condition begins: at its start, after `and`
/// and `or`, and after `not`.
#[rstest]
#[case::at_its_start("ls | where ⌶")]
#[case::after_and("ls | where size > 10mb and ⌶")]
#[case::after_or("ls | where name == 'a' or ⌶")]
#[case::after_not("ls | where not ⌶")]
#[case::after_and_not("ls | where size > 1kb and not ⌶")]
#[case::after_a_negated_condition("ls | where not size > 1kb and ⌶")]
#[case::after_a_group("ls | where not (size > 1kb) or not ⌶")]
fn a_condition_names_a_column_wherever_one_begins(#[case] line: &str) {
    shell().at(line).describes(&LS);
}

/// Every command that takes a column offers the columns of its input, after its flags and after
/// the arguments it takes before one.
#[rstest]
fn a_command_that_takes_a_column_offers_those_of_its_input(
    #[values(
        "sort-by",
        "select",
        "reject",
        "get",
        "group-by",
        "update",
        "upsert",
        "insert",
        "move",
        "move --after",
        "uniq-by",
        "rename -c",
        "default 0"
    )]
    command: &str,
) {
    shell().at(&format!("ls | {command} ⌶")).describes(&LS);
}

/// With nothing piped in there are no columns to offer.
#[rstest]
#[case::a_condition("where ⌶")]
#[case::a_command("uniq-by ⌶")]
#[case::after_a_list("ls | each {|row| $row.name } | where ⌶")]
fn nothing_is_a_column_without_a_table(#[case] line: &str) {
    let asked = shell().at(line);
    let columns: Vec<_> = asked
        .offers
        .iter()
        .filter(|offer| LS.iter().any(|(_, kind)| offer.kind() == *kind))
        .collect();
    assert!(columns.is_empty(), "`{line}` offers columns: {columns:?}");
}

/// The table is followed through what the user defined: a command that ends in one, whichever
/// branch it ends in, and a variable that holds one.
#[rstest]
#[case::a_definition("lsw | where ⌶")]
#[case::a_definition_that_shadows_the_command("ls | where ⌶")]
#[case::a_branch_of_a_match("pick 1 | where ⌶")]
#[case::the_body_of_a_try("guarded | where ⌶")]
#[case::a_variable("let rows = ls-builtin; $rows | get ⌶")]
#[case::the_path_of_a_variable("let rows = ls-builtin; $rows.⌶")]
#[case::a_variable_of_a_variable("let a = ls-builtin; do { let b = $a; $b | get ⌶ }")]
#[case::filters_that_keep_every_column(
    "ls-builtin | where size > 1kb | sort-by size | first 3 | get ⌶"
)]
fn a_table_is_followed_through_definitions(#[case] line: &str) {
    shell()
        .with_source(
            "alias ls-builtin = ls
             def lsw [] { ls-builtin | sort-by type }
             def ls [...args: glob] {
                 if ($args | is-empty) { ls-builtin --all | sort-by type name } else {
                     ls-builtin --all ...$args | sort-by type name
                 }
             }
             def pick [n: int] { match $n { 1 => { ls-builtin }, _ => null } }
             def guarded [] { try { ls-builtin } catch { [] } }",
        )
        .at(line)
        .describes(&LS);
}

/// A command that changes the columns changes what the next one is offered, and a column that
/// was given is not offered again.
#[rstest]
#[case::what_is_typed_of_one("ls | where si⌶", &[("size", "filesize")])]
#[case::what_is_typed_after_not("ls | where not si⌶", &[("size", "filesize")])]
#[case::the_keys_of_a_record("{a: 1, b: 2} | get ⌶", &[("a", "int"), ("b", "int")])]
#[case::those_not_yet_given("ls | sort-by size --reverse ⌶", &[LS[0], LS[1], LS[3]])]
#[case::those_selected("ls | select name size | get ⌶", &[LS[0], LS[2]])]
#[case::those_not_rejected("ls | reject name | where ⌶", &LS[1..])]
#[case::one_inserted("ls | insert ext 'md' | where ex⌶", &[("ext", "string")])]
#[case::those_of_a_table_that_is_written(
    "let rows = [[a b]; [1 'x']]; $rows | get ⌶",
    &[("a", "int"), ("b", "string")]
)]
#[case::those_a_variable_holds("let files = (ls); $files | get ⌶", &LS)]
#[case::those_of_both("ls | merge [[ext]; ['md']] | get ⌶", &[LS[0], LS[1], LS[2], LS[3], ("ext", "string")])]
#[case::those_of_a_record_in_both("{a: {b: 1}} | merge deep {a: {c: 'x'}} | get a.⌶", &[("b", "int"), ("c", "string")])]
#[case::none_where_a_side_is_unknown("def f [x] { {a: 1} | merge $x | get ⌶", &[])]
#[case::those_joined("[[a]; [1]] | join [[a b]; [1 2]] a | get ⌶", &[("a", "int"), ("b", "int")])]
#[case::a_joined_one_whose_name_is_taken(
    "[[a b]; [1 x]] | join [[a b]; [1 2]] a | get ⌶",
    &[("a", "int"), ("b", "string"), ("b_", "int")]
)]
#[case::those_joined_by_two_keys(
    "[[a]; [1]] | join [[b a]; [1 x]] a b | get ⌶",
    &[("a", "int"), ("b", "int"), ("a_", "string")]
)]
#[case::those_joined_and_renamed(
    "[[a]; [1]] | join --prefix p_ --suffix _r [[a b]; [1 2]] a | get ⌶",
    &[("a", "int"), ("p_b_r", "int")]
)]
#[case::those_of_the_input_alone("[[a]; [1]] | join --anti [[a b]; [1 2]] a | get ⌶", &[("a", "int")])]
#[case::none_where_a_joined_name_is_unknown("def f [s] { [[a]; [1]] | join --suffix $s [[a b]; [1 2]] a | get ⌶", &[])]
#[case::one_of_a_record("version | get maj⌶", &[("major", "int")])]
fn a_command_changes_the_columns_of_the_next(#[case] line: &str, #[case] columns: &[(&str, &str)]) {
    shell().at(line).describes(columns);
}

/// `rename` renames by position, by name, or with a closure, and a closure's names are not
/// known until it runs.
#[rstest]
#[case::the_first("ls | rename foo | get ⌶", &["foo", "type", "size", "modified"])]
#[case::the_first_for_a_row("ls | rename foo | each {|r| $r.⌶", &["foo", "type", "size", "modified"])]
#[case::by_name(
    "ls | rename --column {name: nom, size: bytes} | each {|r| $r.⌶",
    &["nom", "type", "bytes", "modified"]
)]
#[case::more_than_there_are("ls | rename a b c d e | each {|r| $r.⌶", &["a", "b", "c", "d"])]
#[case::with_a_closure("ls | rename --block { str upcase } | each {|r| $r.⌶", &[])]
fn renamed_columns_are_offered_under_their_new_names(#[case] line: &str, #[case] columns: &[&str]) {
    shell().at(line).lists(columns);
}

/// Columns that a command only has with a flag, or that are those of the machine, are read from
/// what the command gives.
#[rstest]
// `readonly` is a column of `ls --long` everywhere; `mode` is one on Unix only.
#[case::with_a_flag("ls --long | get ⌶", &["readonly", "name"])]
#[case::of_the_machine("sys host | get ⌶", &["hostname"])]
fn columns_are_read_from_what_a_command_gives(#[case] line: &str, #[case] columns: &[&str]) {
    shell().at(line).includes(columns);
}

/// A completer a command names for an argument is told what is piped into the command: its
/// type, and its columns when it is a table.
#[rstest]
#[case::nothing("probe ⌶", &["", "nothing"])]
#[case::a_list("[1 2] | probe ⌶", &["", "list<int>"])]
#[case::a_table(
    "ls | probe ⌶",
    &[
        "name+type+size+modified",
        "table<name: string, type: string, size: filesize, modified: datetime>",
    ]
)]
fn a_completer_is_told_what_is_piped_in(
    #[values("def probe [x: string@told] {}", "extern probe [x: string@told]")] probe: &str,
    #[case] line: &str,
    #[case] told: &[&str],
) {
    shell()
        .with_source(&format!(
            "def told [place: record] {{
                 [$place.input.type, ($place.input.columns? | default [] | get name | str join '+')]
             }}
             {probe}"
        ))
        .at(line)
        .offers(told);
}

/// Where a column is named, only columns are offered, whatever is typed of one and whatever
/// the files around are called; and a row of a closure has the columns `get` would be given.
#[test]
fn only_columns_are_offered_where_a_column_is_named() {
    const NAMING: &[&str] = &[
        "where ",
        "select ",
        "reject ",
        "get ",
        "sort-by ",
        "group-by ",
        "update ",
        "upsert ",
        "insert ",
        "move ",
        "uniq-by ",
        "default 0 ",
        "move --after ",
        "$in.",
        "each {|r| $r.",
    ];
    const TABLES: &[&str] = &[
        "ls",
        "ls | select name size",
        "ls | reject name",
        "ls | sort-by size | first 2",
        "ls | insert x 1",
        "ls | enumerate",
        "ls | rename a b",
        "ls | rename --column {name: n}",
        "ls | where size >= 0b",
        "ls | uniq-by type",
        "[[a b]; [1 2]] | insert c 3 | rename x",
    ];
    let shell = shell();
    laws::every(
        32,
        (
            prop::sample::select(NAMING),
            "[a-z]{0,3}(\\.[a-z]{0,3})?",
            prop::sample::select(TABLES),
        ),
        |(naming, typed, table)| {
            let asked = shell.at(&format!("ls | {naming}{typed}"));
            if let Some(other) = asked
                .values()
                .into_iter()
                .find(|value| LS.iter().all(|(column, _)| column != value))
            {
                return Err(format!("`{}` offers `{other}`", asked.shown()));
            }
            let of_a_row = shell.at(&format!("{table} | each {{|r| $r."));
            let of_get = shell.at(&format!("{table} | get "));
            if of_a_row.values() != of_get.values() {
                return Err(format!(
                    "a row of `{table}` has {:?}, and `get` is offered {:?}",
                    of_a_row.values(),
                    of_get.values()
                ));
            }
            Ok(())
        },
    );
}
