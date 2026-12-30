//! A slip in what was typed, offered as it was meant: taking the offer writes the line right.

use super::shell::{Shell, program};
use rstest::rstest;

/// A table to write conditions on.
const ROWS: &str = "[[size name]; [1kb a]]";

fn shell() -> Shell {
    Shell::new().with_programs(&["cargo"]).with_source(
        "def gtool [] {}
         def 'gtool checkout' [target: string] {}",
    )
}

/// The line after its best offer is taken.
fn repaired(line: &str) -> String {
    let asked = shell().at(line);
    let best = asked.offers.first();
    best.unwrap_or_else(|| panic!("nothing is offered for `{line}`"))
        .taken
        .clone()
}

/// A space that was forgotten after a command is put back.
#[rstest]
#[case::after_a_command("echohello⌶", "echo hello ⌶")]
#[case::after_a_subcommand("gtool checkoutmain⌶", "gtool checkout main ⌶")]
fn a_forgotten_space_is_put_back(#[case] line: &str, #[case] meant: &str) {
    assert_eq!(repaired(line), meant);
}

/// A word that names a program begins with no other command, however it is spelled.
#[rstest]
#[case::a_program_that_begins_with_a_command("lsof⌶")]
#[case::with_arguments("lsof⌶ -i")]
fn a_program_is_not_read_as_a_command_and_its_argument(#[case] line: &str) {
    for offer in Shell::new().with_programs(&["lsof"]).at(line).offers {
        assert!(!offer.taken.starts_with("ls "), "{}", offer.taken);
    }
}

/// A word is split only at a command that the sigil it is written against can name.
#[rstest]
#[case::a_command_as_a_program("^echohello⌶", None)]
#[case::a_program_that_a_command_wraps("^gtoolmain⌶", Some("^gtool main ⌶"))]
#[case::a_custom_command_as_a_builtin("%gtoolmain⌶", None)]
#[case::a_builtin("%echohello⌶", Some("%echo hello ⌶"))]
#[case::a_shadowed_builtin("%lsal⌶", Some("%ls al ⌶"))]
fn a_word_is_split_at_what_its_sigil_names(#[case] line: &str, #[case] meant: Option<&str>) {
    let shell = Shell::new().with_programs(&["gtool"]);
    let asked = shell.with_source("def gtool [] {}; def ls [] {}").at(line);
    let taken = asked.offers.iter().map(|offer| offer.taken.as_str());
    assert_eq!(taken.collect::<Vec<_>>(), Vec::from_iter(meant));
}

/// A word is split at a program only where a program is offered: not in a value, and not once the
/// shell is told not to look for any.
#[test]
fn a_word_is_split_at_a_program_where_one_is_offered() {
    let shell = shell();
    let (command, value) = ("cargobuild⌶", "$env.FOO = cargobuild⌶");
    assert_eq!(repaired(command), "cargo build ⌶");
    shell.at(value).offers(&[]);
    let shell = shell.with_source("$env.config.completions.external.enable = false");
    shell.at(command).offers(&[]);
}

/// A program whose name was mistyped is the one offer for the name, once its arguments are
/// being typed.
#[test]
fn a_mistyped_program_is_offered_for_its_name() {
    let asked = shell().at("crgo build ⌶");
    asked.offers(&[&program("cargo")]);
    assert_eq!(
        asked.taking(&program("cargo")),
        format!("{} build ⌶", program("cargo"))
    );
}

/// A word of one or two letters is a slip or two from every other short name, so it is taken
/// for none of them: what follows it is completed as the arguments of a program the shell does
/// not know.
#[rstest]
#[case::one_letter("z no⌶")]
#[case::two_letters("md no⌶")]
fn a_short_word_is_taken_for_no_other(#[case] line: &str) {
    Shell::new()
        .with_programs(&["zic", "md5"])
        .with_files(&["notes.txt"])
        .at(line)
        .offers(&["notes.txt"]);
}

/// An operator as another language writes it is the one offer after its condition, and taking
/// it writes the operator of this one.
#[rstest]
#[case::assignment("=", "==")]
#[case::strict_equality("===", "==")]
#[case::an_arrow("=>", ">=")]
#[case::a_diamond("<>", "!=")]
#[case::ampersands("&&", "and")]
#[case::bars("||", "or")]
fn an_operator_of_another_language_is_rewritten(#[case] written: &str, #[case] meant: &str) {
    let asked = shell().at(&format!("{ROWS} | where size {written} 1b ⌶"));
    assert_eq!(asked.offers.len(), 1, "{:?}", asked.values());
    assert_eq!(
        asked.offers[0].taken,
        format!("{ROWS} | where size {meant} 1b ⌶")
    );
}

/// A unit that was typed apart from its number is joined to it.
#[test]
fn a_unit_typed_apart_from_its_number_is_joined() {
    assert_eq!(
        repaired(&format!("{ROWS} | where size > 1 kb ⌶")),
        format!("{ROWS} | where size > 1kb ⌶")
    );
}
