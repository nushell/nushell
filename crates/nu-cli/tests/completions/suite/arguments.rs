//! The arguments of a command that were given: they are not offered again, and one the command
//! does not declare does not cost it the rest.

use super::shell::Shell;
use rstest::rstest;

/// What was given is not offered again: a value of a completer, a column, and a flag under
/// either of its names.
#[rstest]
#[case::a_value("pick one ⌶", &["two", "three"])]
#[case::two_values("pick one three ⌶", &["two"])]
#[case::a_column("[[name type size]; [a b 1]] | select name type ⌶", &["size"])]
#[case::a_flag("pick --alpha --⌶", &["--beta", "--help"])]
#[case::a_flag_given_short("pick -a --⌶", &["--beta", "--help"])]
fn what_was_given_is_not_offered_again(#[case] line: &str, #[case] left: &[&str]) {
    Shell::new()
        .by_prefix()
        .with_source(
            "def names [] { [one two three] }
             def pick [--alpha(-a), --beta, ...rest: string@names] {}",
        )
        .at(line)
        .lists(left);
}

/// A declaration that lacks an option is a common one. The option is read as the parser reads
/// it, as a switch, and the words after it keep their places, whichever way the command says
/// what it takes.
#[rstest]
fn an_option_that_is_not_declared_is_read_as_a_switch(
    #[values("string@images", "string@images.value", "string@[ubuntu alpine]")] image: &str,
) {
    let shell = Shell::new()
        .by_prefix()
        .with_files(&["notes.txt"])
        .with_source(&format!(
            "def images [] {{ [ubuntu alpine] }}
             extern box [--rm, image: {image}, ...files: path]"
        ));
    shell.at("box --privileged ⌶").offers(&["alpine", "ubuntu"]);
    shell.at("box --privileged u⌶").offers(&["ubuntu"]);
    shell.at("box --privileged ubuntu ⌶").offers(&["notes.txt"]);
    shell.at("box --privileged --⌶").offers(&["--rm"]);
}

/// After `--` no word is a flag: what the command's completer gives that begins with a dash is
/// offered, and the command's own flags are not.
#[rstest]
#[case::a_dash("tool -- -⌶", &["--amend", "-a"])]
#[case::more_of_one("tool -- --am⌶", &["--amend"])]
fn after_two_dashes_no_word_is_a_flag(#[case] line: &str, #[case] offered: &[&str]) {
    Shell::new()
        .by_prefix()
        .with_source(
            "def words [] { ['--amend' '-a' main] }
             def tool [--verbose, ...word: string@words] {}",
        )
        .at(line)
        .offers(offered);
}

/// A route hole's body applies once a word is read in its place, after the options of the extern
/// without it: a flag before the word doesn't cost the hole its place.
#[rstest]
#[case::right_after("box run alpine ⌶")]
#[case::after_a_switch("box run --rm alpine ⌶")]
#[case::after_a_value("box run --name web alpine ⌶")]
fn a_route_hole_keeps_its_place_after_a_flag(#[case] line: &str) {
    Shell::new()
        .by_prefix()
        .with_source(
            "def shells [] { [sh bash] }
             extern box []
             extern \"box run\" [--rm, --name: string, image: string, ...args: string]
             extern \"box run <image: string>\" [...command: string@shells]",
        )
        .at(line)
        .offers(&["bash", "sh"]);
}

/// An alias that names a subcommand by another word (`alias "box sh" = box shell`) completes as
/// the subcommand does: its flags and its values.
#[rstest]
#[case::its_flags("box sh --⌶", &["--force", "--quiet"])]
#[case::its_values("box sh -f ⌶", &["dev", "main"])]
#[case::by_its_own_name("box shell -f ⌶", &["dev", "main"])]
fn an_alias_of_a_subcommand_completes_as_the_subcommand(
    #[case] line: &str,
    #[case] offers: &[&str],
) {
    Shell::new()
        .by_prefix()
        .with_source(
            "extern box []
             extern \"box shell\" [--force(-f), --quiet, image: string@[main dev]]
             alias \"box sh\" = box shell",
        )
        .at(line)
        .offers(offers);
}
