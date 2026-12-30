//! The completer a user sets for the programs the shell has no word of: its answer is what is
//! offered, and the shell adds to it only how a file is shown.

use super::shell::Shell;
use rstest::rstest;

/// A directory with more in it than the completer lists.
fn answering(answer: &str) -> Shell {
    Shell::new()
        .with_files(&["Cargo.toml", "my notes.md", "notes.md", "crates/"])
        .with_completer(&format!("{{|place| {answer}}}"))
}

/// The answer is all that is offered, in its order, whatever else the directory has and
/// whatever was typed: a completer that lists some files means the others not to be taken, and
/// one that lists the files of another place means those.
#[rstest]
#[case::some_of_the_files("git add ⌶", "[notes.md Cargo.toml]", &["notes.md", "Cargo.toml"])]
#[case::whatever_was_typed("git add n⌶", "[Cargo.toml]", &["Cargo.toml"])]
#[case::a_file_and_a_flag("hx ⌶", "['Cargo.toml ' '--version ']", &["Cargo.toml", "--version"])]
#[case::files_of_another_place("jump ⌶", "[/usr/bin /usr/lib]", &["/usr/bin", "/usr/lib"])]
#[case::words_that_are_no_files("git checkout ⌶", "[main crates]", &["main", "crates"])]
#[case::nothing("hx ⌶", "[]", &[])]
fn the_answer_is_what_is_offered(
    #[case] line: &str,
    #[case] answer: &str,
    #[case] offers: &[&str],
) {
    answering(answer).at(line).lists(offers);
}

/// A file of the answer is taken as the shell takes a file: quoted where its name must be, with
/// a space after a file and none after a directory. A word that was answered with a space is
/// taken with one.
#[rstest]
#[case::a_file("hx C⌶", "['Cargo.toml ']", "hx Cargo.toml ⌶")]
#[case::a_directory("hx c⌶", "[crates/]", "hx crates/⌶")]
#[case::a_name_with_a_space("hx m⌶", "['my notes.md']", "hx `my notes.md` ⌶")]
#[case::a_flag("hx --v⌶", "['--version ']", "hx --version ⌶")]
fn a_file_of_the_answer_is_taken_as_a_file(
    #[case] line: &str,
    #[case] answer: &str,
    #[case] taken: &str,
) {
    let asked = answering(answer).at(line);
    assert_eq!(asked.offers.len(), 1, "{:?}", asked.values());
    assert_eq!(asked.offers[0].taken, taken);
}

/// A completer that declines leaves the word to the shell, which offers its files for it.
#[test]
fn a_word_the_completer_declines_is_a_file() {
    answering("null")
        .at("hx no⌶")
        .lists(&["notes.md", "`my notes.md`"]);
}
