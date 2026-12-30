//! The keys of a record that is being written, read from what the record is for: the records
//! beside it, the type of the parameter it is given to, the value it replaces, the table it is
//! merged into.

use super::shell::Shell;
use rstest::rstest;

fn shell() -> Shell {
    Shell::new().with_source(
        "def configure [settings: record<depth: int, name: string>] {}
         $env.settings = {depth: 1, name: x}
         const path_name = 'PATH'",
    )
}

/// The keys offered are those the record may have, without the ones it has; and after a key,
/// the values the records beside it have for it.
#[rstest]
#[case::of_the_record_beside_it("[{os: linux, arch: x86}, {⌶", &["os: ", "arch: "])]
#[case::without_the_one_it_has("[{os: linux, arch: x86}, {os: mac, ⌶", &["arch: "])]
#[case::the_values_of_a_key("[{os: linux, arch: x86}, {os: mac}, {os: ⌶", &["linux", "mac"])]
#[case::of_the_type_of_a_parameter("configure {⌶", &["depth: ", "name: "])]
#[case::of_the_type_without_the_one_it_has("configure {depth: 1, ⌶", &["name: "])]
#[case::of_the_value_it_replaces("$env.settings = {⌶", &["depth: ", "name: "])]
#[case::of_the_table_it_is_merged_into("[[name size]; [a 1]] | merge {⌶", &["name: ", "size: "])]
#[case::the_column_of_the_row_it_is_made_from("[[name size]; [a 1]] | each { {name: ⌶", &["$in.name"])]
fn the_keys_of_a_record_are_read_from_what_it_is_for(#[case] line: &str, #[case] keys: &[&str]) {
    shell().at(line).lists(keys);
}

/// A `{` that begins a closure begins no record, and no key is offered in it.
#[test]
fn a_closure_has_no_keys() {
    let asked = shell().at("[{a: 1}] | each {|x| ⌶");
    let keys: Vec<_> = asked
        .values()
        .into_iter()
        .filter(|v| v.ends_with(": "))
        .collect();
    assert!(keys.is_empty(), "offered the keys {keys:?}");
}

/// A key of a record can be the value of a variable, wherever the record is.
#[rstest]
#[case::the_first_key("load-env {$path_⌶")]
#[case::a_later_key("let made = {a: 1, $path_⌶")]
#[case::in_an_argument("print {a: 1, $path_⌶")]
#[case::before_its_value("load-env {a: 1, $path_⌶: 2}")]
fn a_key_that_is_a_variable_is_completed_as_one(#[case] line: &str) {
    shell().at(line).offers(&["$path_name"]);
}
