//! What the machine has, offered to the programs that take it: the processes that run, the
//! signals, the users and their groups, and the variables of the environment. And the keywords
//! that are only ever the first word of a command.

use super::shell::{Shell, dir};
use rstest::rstest;

/// A directory with a file and a folder in it, which nothing here is to offer.
fn shell() -> Shell {
    Shell::new()
        .with_wrappers()
        .by_prefix()
        .with_files(&["notes.txt", "docs/"])
        .with_programs(&["git"])
        .with_source("$env.SYSTEM_TEST_VAR = 1")
}

/// A keyword that is the first word of several commands goes on with their second, and the
/// two are taken as one name.
#[rstest]
#[case::every_export(
    "export ⌶",
    &[
        "export alias",
        "export const",
        "export def",
        "export extern",
        "export module",
        "export type",
        "export use",
    ]
)]
#[case::an_export("export d⌶", &["export def"])]
#[case::every_overlay("overlay ⌶", &["overlay hide", "overlay list", "overlay new", "overlay use"])]
#[case::an_overlay("overlay u⌶", &["overlay use"])]
#[case::a_word_that_is_none("export zzz⌶", &[])]
fn a_keyword_goes_on_with_its_second_word(#[case] line: &str, #[case] commands: &[&str]) {
    let asked = shell().at(line);
    asked.offers(commands);
    for offer in &asked.offers {
        assert_eq!(offer.span, 0..asked.cursor, "`{}` replaces", offer.value);
    }
}

/// An option whose value is no file offers no files, and the program that the wrapper runs
/// does not begin there.
#[rstest]
fn the_value_of_an_option_is_not_a_file(
    #[values("sudo -C ⌶", "nice -n ⌶", "timeout -k ⌶", "env -S ⌶")] line: &str,
) {
    shell().at(line).offers_nothing();
}

/// A process is offered by its number, and is found by its name as well.
#[test]
fn a_process_is_offered_by_its_number_and_found_by_its_name() {
    let shell = shell();
    let own = std::process::id().to_string();

    let every = shell.at("kill ⌶");
    assert!(every.offer(&own).description.is_some());
    let not_numbers: Vec<_> = every
        .values()
        .into_iter()
        .filter(|value| value.parse::<u32>().is_err())
        .collect();
    assert!(not_numbers.is_empty(), "offered {not_numbers:?}");

    let exe = std::env::current_exe().expect("the test is a program");
    let name: String = exe
        .file_name()
        .and_then(|name| name.to_str())
        .expect("its name is text")
        .chars()
        .take(10)
        .collect();
    shell
        .at(&format!("kill {name}⌶"))
        .includes(&[own.as_str()])
        .excludes(&["notes.txt", &dir("docs")]);
}

/// A signal is offered where one is taken, and a file where the same program takes a file.
#[test]
fn a_signal_is_offered_where_one_is_taken() {
    let shell = shell();
    shell
        .at("timeout -s ⌶")
        .includes(&["TERM", "KILL"])
        .excludes(&["notes.txt", &dir("docs")]);
    shell.at("time -o ⌶").offers(&["notes.txt", &dir("docs")]);
}

/// A variable that `env` is to set is taken with its `=`, and the value is typed right after.
#[test]
fn a_variable_of_the_environment_is_taken_with_its_equals_sign() {
    let asked = shell().at("env SYSTEM_⌶");
    asked.lists(&["SYSTEM_TEST_VAR="]);
    assert_eq!(asked.taking("SYSTEM_TEST_VAR="), "env SYSTEM_TEST_VAR=⌶");
}

/// The users of the machine are offered where a user is named, the one who asks first; and
/// after the `:` of an owner, the groups.
#[cfg(unix)]
#[test]
fn users_and_groups_are_offered_where_they_are_named() {
    use nix::unistd::{Group, Uid, User};
    let Some(me) = User::from_uid(Uid::current()).ok().flatten() else {
        return;
    };
    let shell = shell().with_source(
        "def 'nu-complete owner' [] { {builtin: owner} }
         extern chown [owner: string@'nu-complete owner', ...files: path]",
    );
    for line in [
        "sudo -u ⌶",
        "sudo -Eu ⌶",
        "sudo --user ⌶",
        "doas -u ⌶",
        "chown ⌶",
    ] {
        shell
            .at(line)
            .first(&me.name)
            .excludes(&["notes.txt", &dir("docs")]);
    }
    // Once the user is given, what follows is the program to run as them.
    shell.at("sudo -u root ⌶").excludes(&[me.name.as_str()]);

    let Some(group) = Group::from_gid(me.gid).ok().flatten() else {
        return;
    };
    let asked = shell.at(&format!("chown {}:⌶", me.name));
    asked.includes(&[group.name.as_str()]);
    for offer in &asked.offers {
        assert_eq!(offer.span, asked.cursor..asked.cursor);
    }
}
