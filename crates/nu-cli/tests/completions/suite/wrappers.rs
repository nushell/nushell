//! Programs that run another program: `sudo`, `env`, `timeout`, `xargs`. What follows the
//! options of the wrapper is a command line of its own, and is completed as one.

use super::{
    laws,
    shell::{Shell, dir, program},
};
use proptest::{collection::vec, sample::select};
use rstest::rstest;

/// The beginnings of lines that run a program: each wrapper, with the options it takes that
/// have a value, in each way the value is written.
#[rustfmt::skip]
const WRAPPERS: &[&str] = &[
    "sudo", "sudo -u root", "sudo -Eu root", "sudo -E -u root", "sudo --user=root", "sudo --user root",
    "sudo -E FOO=1", "sudo --", "doas", "doas -u root", "doas -C /etc/doas.conf -s", "env", "env A=1 B=2",
    "env -i -u A", "env -i - A=1", "env -", "env -S 'a b' A=1", "nice", "nice -n 5", "nice -n5", "nice -10",
    "nice --adjustment=5", "nohup", "time", "time -p -o out", "timeout 5", "timeout -s KILL 5",
    "timeout --kill-after=1 5", "^watch -n 2", "^watch -d -t", "xargs", "xargs -n 1 -I {}", "xargs -0 -P 4",
    "exec", "exec -a name",
];

/// A directory with a file and a folder, and five programs, two of which begin with `gi`.
fn shell() -> Shell {
    Shell::new()
        .with_wrappers()
        .with_files(&["notes.txt", "docs/"])
        .with_programs(&["git", "gitk", "grep", "sleep", "ls"])
        .with_source(
            "extern git [--paginate(-p)]
             def mytool [--verbose] {}
             alias s = sudo -u root",
        )
}

/// What `line` offers when it is to offer the two programs that begin with `gi`, over the `gi`
/// that was typed; or what it offers instead.
fn offers_the_programs(shell: &Shell, line: &str) -> Result<(), String> {
    let asked = shell.at(line);
    let replaced = |offer: &super::shell::Offer| asked.line.get(offer.span.clone()) == Some("gi");
    // On Windows the `git` that is declared is not the `git.exe` it runs, and may be offered
    // beside it, as `sleep` is beside `sleep.exe`.
    let programs: Vec<_> = (asked.values().into_iter())
        .filter(|value| !(cfg!(windows) && *value == "git"))
        .collect();
    if programs == [program("git"), program("gitk")] && asked.offers.iter().all(replaced) {
        Ok(())
    } else {
        Err(format!("`{line}` offers {:?}", asked.offers))
    }
}

/// What follows a wrapper and its options is the program it runs.
#[test]
fn a_wrapper_is_followed_by_the_program_it_runs() {
    let shell = shell();
    let wrong: Vec<_> = WRAPPERS
        .iter()
        .map(|wrapper| format!("{wrapper} gi"))
        .chain(["s gi", "ls | sudo gi", "sudo gi⌶ > log"].map(Into::into))
        .filter_map(|line| offers_the_programs(&shell, &line).err())
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A wrapper runs a wrapper, as deep as they are written.
#[test]
fn wrappers_run_wrappers() {
    let shell = shell();
    laws::every(96, vec(select(WRAPPERS), 1..5), |wrappers| {
        offers_the_programs(&shell, &format!("{} gi", wrappers.join(" ")))
    });
}

/// A wrapper runs a program, so it is not offered the commands of the shell; and the command
/// line it runs is completed as the program's: its flags where they are known, and files.
#[rstest]
#[case::a_file("sudo cat no⌶", "no", &["notes.txt"])]
#[case::a_file_after_a_setting("env A=1 cat no⌶", "no", &["notes.txt"])]
#[case::a_file_after_a_time("timeout 5 cat no⌶", "no", &["notes.txt"])]
#[case::a_file_after_exec("exec cat no⌶", "no", &["notes.txt"])]
#[case::a_directory("sudo -u root cat do⌶", "do", &[&*dir("docs")])]
#[case::a_flag_of_the_program("sudo git --pag⌶", "--pag", &["--paginate"])]
#[case::a_flag_after_a_setting("env A=1 git --pag⌶", "--pag", &["--paginate"])]
#[case::a_flag_after_a_time("timeout 5 git --pag⌶", "--pag", &["--paginate"])]
#[case::a_flag_of_a_command_of_the_shell("sudo mytool --ver⌶", "--ver", &["--verbose"])]
#[case::no_flag_of_a_command_the_program_shadows("sudo ls --a⌶", "--a", &[])]
fn the_line_a_wrapper_runs_is_completed_as_its_own(
    #[case] line: &str,
    #[case] typed: &str,
    #[case] offers: &[&str],
) {
    shell().at(line).offers(offers).replaces(typed);
}

/// A program is what a wrapper is offered: none of the commands of the shell that are typed
/// the same.
#[rstest]
fn a_wrapper_is_offered_programs_only(
    #[values("sudo l⌶", "env A=1 l⌶", "timeout 5 l⌶", "exec l⌶")] line: &str,
) {
    shell()
        .at(line)
        .includes(&[&program("ls")])
        .excludes(&["let", "grid", "group-by"]);
}

/// What is typed of a program finds it, and no command of the shell beside it; whatever comes
/// after it on the line. A program declared with `extern` is one too.
#[test]
fn what_is_typed_after_a_wrapper_finds_the_program() {
    for line in ["sudo gr⌶", "sudo gr⌶ > log"] {
        shell()
            .at(line)
            .includes(&[program("grep").as_str(), "valgrind"])
            .excludes(&["group-by", "grid"])
            .replaces("gr");
    }
}

/// `env -` is `env -i`, and is offered as it is typed, not before.
#[test]
fn a_lone_dash_is_an_option_of_env() {
    let shell = shell();
    shell.at("env ⌶").excludes(&["-"]);
    shell.at("env -⌶").includes(&["-"]);
}

/// The completer of the user is asked about the line the wrapper runs, and about the wrapper
/// itself where its own options are typed.
#[rstest]
#[case::the_program("sudo grep ch⌶", "grep ch", "ch")]
#[case::after_options("sudo -Eu root grep ch⌶", "grep ch", "ch")]
#[case::after_settings("env A=1 B=2 grep ch⌶", "grep ch", "ch")]
#[case::after_wrappers("sudo env FOO=1 timeout 5 grep ch⌶", "grep ch", "ch")]
#[case::after_exec("exec grep ch⌶", "grep ch", "ch")]
#[case::a_new_word("sudo -u root grep checkout ⌶", "grep checkout ", "")]
fn the_completer_is_asked_about_the_line_a_wrapper_runs(
    #[case] line: &str,
    #[case] asked_about: &str,
    #[case] typed: &str,
) {
    shell()
        .with_completer("{|words| [$'asked:[($words | str join ' ')]']}")
        .at(line)
        .lists(&[&format!("asked:[{asked_about}]")])
        .replaces(typed);
}

/// The options of a wrapper are its own, declared with it: the completer of the user is not
/// asked about them.
#[test]
fn the_options_of_a_wrapper_are_its_own() {
    shell()
        .with_completer("{|words| [$'asked:[($words | str join ' ')]']}")
        .at("sudo --back⌶")
        .offers(&["--background"])
        .replaces("--back");
}

/// A command the shell knows is completed by the shell behind any wrapper, and the completer
/// of the user is not asked.
#[rstest]
fn a_known_command_is_not_handed_to_the_completer(
    #[values(
        "sudo",
        "doas -u root",
        "env A=1 B=2",
        "timeout 5 sudo",
        "nice -n 5",
        "nohup",
        "xargs -n 1"
    )]
    wrapper: &str,
) {
    shell()
        .with_completer("{|words| [$'asked:[($words | str join ' ')]']}")
        .at(&format!("{wrapper} mytool --ver"))
        .lists(&["--verbose"]);
}

/// An `extern` hands its arguments to the command line of another with `argv-of`: the flags
/// and values of that command, beside its own.
#[rstest]
#[case::its_values("bar view ⌶", &["dev", "main"])]
#[case::its_flags("bar view -⌶", &["--oneline"])]
#[case::its_values_after_a_flag("bar view --oneline ⌶", &["dev", "main"])]
#[case::its_commands("bar each ⌶", &["each", "log", "view", "wrap"])]
#[case::a_command_of_it("bar each log --oneline ⌶", &["dev", "main"])]
#[case::beside_its_own_flags("bar wrap --⌶", &["--oneline", "--own"])]
#[case::without_a_flag_that_was_given("bar wrap --own --⌶", &["--oneline"])]
fn an_extern_hands_its_arguments_to_another_command(#[case] line: &str, #[case] offers: &[&str]) {
    Shell::new()
        .by_prefix()
        .with_source(
            "extern 'bar log' [--oneline, rev?: string@[main dev]]
             extern 'bar view' [...opts: string@(argv-of 'bar log')]
             extern 'bar each' [...cmd: string@(argv-of bar)]
             extern 'bar wrap' [--own, ...opts: string@(argv-of 'bar log')]",
        )
        .at(line)
        .offers(offers);
}
